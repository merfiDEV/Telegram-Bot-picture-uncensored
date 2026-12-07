use crate::helpers::telegram_escaper::escape_markdown_v2;
use crate::helpers::user_input_helper::try_parse_flag;
use crate::models::bot_state::SharedState;
use crate::search_types::BingImageResult;
use crate::services::bot_stats::BotStatsService;
use crate::services::search_provider_registry::{RoutingSearchService, SearchProviderRegistry};
use crate::services::watermark::WatermarkService;
use base64::Engine;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use teloxide::prelude::*;
use teloxide::types::{
    ChatId, InlineQuery, InlineQueryResult, InlineQueryResultArticle, InlineQueryResultCachedPhoto,
    InlineQueryResultGif, InlineQueryResultPhoto, InputMessageContent, InputMessageContentText,
    ParseMode,
};

/// Аналог Handlers/InlineQueryService.cs.
pub struct InlineQueryService {
    state: SharedState,
    admin_ids: Arc<HashSet<i64>>,
    stats_service: Arc<BotStatsService>,
    search_service: Arc<RoutingSearchService>,
    search_registry: Arc<SearchProviderRegistry>,
    watermark_service: Arc<WatermarkService>,
    http_client: reqwest::Client,
    watermark_upload_lock: Arc<tokio::sync::Semaphore>,
    pub cache_chat_id: Option<i64>,
    pub proxy_base_url: Option<String>,
    pub proxy_listener_started: Arc<AtomicBool>,
    pub bot_username: Mutex<Option<String>>,
}

impl InlineQueryService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        state: SharedState,
        admin_ids: Arc<HashSet<i64>>,
        stats_service: Arc<BotStatsService>,
        search_service: Arc<RoutingSearchService>,
        search_registry: Arc<SearchProviderRegistry>,
        watermark_service: Arc<WatermarkService>,
        http_client: reqwest::Client,
        watermark_upload_lock: Arc<tokio::sync::Semaphore>,
        cache_chat_id: Option<i64>,
        proxy_base_url: Option<String>,
        proxy_listener_started: Arc<AtomicBool>,
    ) -> Self {
        InlineQueryService {
            state,
            admin_ids,
            stats_service,
            search_service,
            search_registry,
            watermark_service,
            http_client,
            watermark_upload_lock,
            cache_chat_id,
            proxy_base_url,
            proxy_listener_started,
            bot_username: Mutex::new(None),
        }
    }

    pub async fn handle(&self, bot: &Bot, inline_query: InlineQuery) -> ResponseResult<()> {
        let query = inline_query.query.trim().to_string();
        if query.is_empty() {
            let result = InlineQueryResultArticle::new(
                "empty-query",
                "🔍 Введите запрос",
                InputMessageContent::Text(InputMessageContentText::new(
                    "Введите запрос после имени бота, и я найду картинки.",
                )),
            )
            .description("Напишите, какую картинку найти. Например: кот в очках");
            let _ = bot
                .answer_inline_query(inline_query.id.clone(), vec![result.into()])
                .cache_time(0)
                .await;
            return Ok(());
        }

        let from_id = inline_query.from.id.0 as i64;
        let is_subscriber = {
            let st = self.state.lock().unwrap();
            st.subscribers.contains(&from_id)
        };
        if !is_subscriber && !self.admin_ids.contains(&from_id) {
            let bot_username = self.bot_username.lock().unwrap().clone();
            let bot_url = bot_username.map(|u| format!("https://t.me/{}?start=register", u));
            let mut result = InlineQueryResultArticle::new(
                "register-required",
                "🔒 Подтвердите регистрацию",
                InputMessageContent::Text(InputMessageContentText::new(
                    "Для использования бота откройте личные сообщения и подтвердите регистрацию.",
                )),
            );
            result = result.description("Нажмите, чтобы перейти в ЛС с ботом");
            if let Some(url) = bot_url {
                if let Ok(u) = url.parse() {
                    result = result.reply_markup(teloxide::types::InlineKeyboardMarkup::new(vec![
                        vec![teloxide::types::InlineKeyboardButton::url(
                            "✅ Перейти в ЛС",
                            u,
                        )],
                    ]));
                }
            }
            let _ = bot
                .answer_inline_query(inline_query.id.clone(), vec![result.into()])
                .cache_time(0)
                .is_personal(true)
                .await;
            return Ok(());
        }

        if query.to_lowercase().starts_with("/logs") {
            return self.handle_logs(bot, inline_query).await;
        }

        // Чёрный список: отклоняем запрещённые запросы.
        {
            let bl = {
                let st = self.state.lock().unwrap();
                st.blacklist.clone()
            };
            if let Some(word) = crate::models::bot_state::find_blacklisted(&query, &bl) {
                crate::log!(
                    "BLOCKED inline query from {}: '{}' (matched '{}')",
                    from_id,
                    query,
                    word
                );
                self.stats_service.record_error("blacklisted");
                let result = teloxide::types::InlineQueryResultArticle::new(
                    "blocked",
                    "🚫 Запрос отклонён",
                    teloxide::types::InputMessageContent::Text(
                        teloxide::types::InputMessageContentText::new(
                            "Такой запрос запрещён и не будет обработан.",
                        ),
                    ),
                );
                let _ = bot
                    .answer_inline_query(inline_query.id.clone(), vec![result.into()])
                    .cache_time(0)
                    .is_personal(true)
                    .await;
                return Ok(());
            }
        }

        let mut query_mut = query.clone();
        let is_pin = try_parse_flag(&mut query_mut, "--pin");
        let is_random = try_parse_flag(&mut query_mut, "--random");
        let offset: i32 = inline_query.offset.parse().unwrap_or(0);

        if is_pin {
            return self
                .handle_pinterest_inline(bot, inline_query, query_mut, from_id)
                .await;
        }
        crate::log!(
            "Inline query from {}: '{}', offset={}, random={}",
            from_id,
            query_mut,
            offset,
            is_random
        );

        self.stats_service.increment_usage();

        let wm_enabled = {
            let st = self.state.lock().unwrap();
            st.is_watermark_enabled
        };
        let result_limit = if wm_enabled { 6 } else { 30 };
        let search_response = self
            .search_service
            .search_images_detailed(&query_mut, offset + 1, result_limit)
            .await;

        if !search_response.response_time.is_zero() {
            self.stats_service
                .record_response_time(search_response.response_time);
            self.stats_service.record_response_time_provider(
                &self.search_registry.active_key(),
                search_response.response_time,
            );
        }
        if let Some(ref err) = search_response.error_type {
            self.stats_service.record_error(err);
        }

        let search_results = search_response.items;
        crate::log!(
            "Search returned {} results for '{}'",
            search_results.len(),
            query_mut
        );

        // Отсекаем «битые» ссылки: мёртвые, отдающие HTML/заглушку или обрезанные файлы.
        // Уже закэшированные в Telegram (file_id) элементы повторно не проверяем.
        let usable_items = self.filter_broken_images(search_results.clone()).await;

        if usable_items.is_empty() {
            let result = InlineQueryResultArticle::new(
                "no-images",
                "😕 Ничего не найдено",
                InputMessageContent::Text(InputMessageContentText::new(format!(
                    "По запросу «{}» не нашлось рабочих изображений. Попробуйте другой запрос.",
                    query_mut
                ))),
            )
            .description("Попробуйте переформулировать запрос");
            let _ = bot
                .answer_inline_query(inline_query.id.clone(), vec![result.into()])
                .cache_time(0)
                .is_personal(true)
                .await;
            self.stats_service.record_request(
                from_id,
                inline_query.from.username.as_deref(),
                &query_mut,
                false,
            );
            return Ok(());
        }

        let selected_items: Vec<BingImageResult> = if is_random && usable_items.len() > 1 {
            use rand::Rng;
            let idx = rand::thread_rng().gen_range(0..usable_items.len());
            vec![usable_items[idx].clone()]
        } else {
            usable_items
        };

        // Тег для рейтинга — сам поисковый запрос; счётчики берём из состояния.
        let (tag_up, tag_down) = {
            let st = self.state.lock().unwrap();
            st.tag_ratings
                .get(&query_mut)
                .map(|r| (r.up, r.down))
                .unwrap_or((0, 0))
        };

        // Сохраняем данные картинок, чтобы в callback рейтинга восстановить тег и кнопку «Перейти на сайт».
        {
            let mut st = self.state.lock().unwrap();
            for item in &selected_items {
                let (btn_text, btn_url) = crate::helpers::telegram_ui_helper::source_button(item);
                st.inline_item_cache.insert(
                    item.id.clone(),
                    crate::models::bot_state::InlineItemInfo {
                        tag: query_mut.clone(),
                        btn_text,
                        btn_url,
                    },
                );
            }
            st.save();
        }

        let mut results: Vec<InlineQueryResult> = Vec::new();
        for item in &selected_items {
            let mut final_url = item.url.clone();
            let thumbnail_url = if item.thumbnail_url.is_empty() {
                item.url.clone()
            } else {
                item.thumbnail_url.clone()
            };

            if wm_enabled && !item.is_gif {
                if let Some(file_id) = self
                    .get_or_upload_watermarked_photo_file_id(bot, item)
                    .await
                {
                    let mut r = InlineQueryResultCachedPhoto::new(item.id.clone(), file_id);
                    r = r.reply_markup(source_markup(item, tag_up, tag_down));
                    results.push(r.into());
                    continue;
                }
                final_url = self.build_proxy_image_url(&item.url);
            } else if !item.is_gif {
                // Кэш превью: если картинка уже отправлялась в чат — отдаём по file_id (мгновенно).
                let cached = {
                    let st = self.state.lock().unwrap();
                    st.preview_cache.get(&item.id).cloned()
                };
                if let Some(file_id) = cached {
                    if !file_id.is_empty() {
                        let mut r = InlineQueryResultCachedPhoto::new(item.id.clone(), file_id);
                        r = r.reply_markup(source_markup(item, tag_up, tag_down));
                        results.push(r.into());
                        continue;
                    }
                }
            }

            let markup = source_markup(item, tag_up, tag_down);
            let final_url_parsed = final_url.parse().unwrap();
            let thumb_parsed = thumbnail_url.parse().unwrap();
            if item.is_gif {
                let mut r =
                    InlineQueryResultGif::new(item.id.clone(), final_url_parsed, thumb_parsed);
                r = r.reply_markup(markup);
                results.push(r.into());
            } else {
                let mut r =
                    InlineQueryResultPhoto::new(item.id.clone(), final_url_parsed, thumb_parsed);
                r = r.reply_markup(markup);
                results.push(r.into());
            }
        }

        let next_offset = if !search_results.is_empty() {
            (offset + search_results.len() as i32).to_string()
        } else {
            String::new()
        };

        let send_result = bot
            .answer_inline_query(inline_query.id.clone(), results)
            .cache_time(300)
            .next_offset(next_offset)
            .await;

        let answered = send_result.is_ok();
        self.stats_service.record_request(
            from_id,
            inline_query.from.username.as_deref(),
            &query_mut,
            answered && !search_results.is_empty() && search_response.error_type.is_none(),
        );

        Ok(())
    }

    /// Инлайн-поиск по Pinterest (флаг --pin). Отдаёт фото с прямым URL (i.pinimg.com).
    async fn handle_pinterest_inline(
        &self,
        bot: &Bot,
        inline_query: InlineQuery,
        query: String,
        from_id: i64,
    ) -> ResponseResult<()> {
        if query.trim().is_empty() {
            let result = InlineQueryResultArticle::new(
                "pin-empty",
                "📌 Введите запрос для Pinterest",
                InputMessageContent::Text(InputMessageContentText::new(
                    "Введите запрос после --pin, например: --pin котики",
                )),
            );
            let _ = bot
                .answer_inline_query(inline_query.id.clone(), vec![result.into()])
                .cache_time(0)
                .is_personal(true)
                .await;
            return Ok(());
        }

        self.stats_service.increment_usage();

        let pins = crate::services::pinterest_search::PinterestSearchService::global()
            .search(&query, 30)
            .await;
        // Отсекаем «битые» пины, чтобы не отдавать мёртвые ссылки.
        let pins = crate::services::image_validator::filter_items(
            &self.http_client,
            pins,
            |pin| pin.item.url.as_str(),
            crate::services::image_validator::CONCURRENCY,
        )
        .await;

        let (tag_up, tag_down) = {
            let st = self.state.lock().unwrap();
            st.tag_ratings
                .get(&query)
                .map(|r| (r.up, r.down))
                .unwrap_or((0, 0))
        };

        let mut results: Vec<InlineQueryResult> = Vec::new();
        for pin in &pins {
            let url = match pin.item.url.parse() {
                Ok(u) => u,
                Err(_) => continue,
            };
            let thumb = match pin.item.thumbnail_url.parse() {
                Ok(u) => u,
                Err(_) => continue,
            };

            let mut caption = String::new();
            if !pin.description.is_empty() {
                caption.push_str(&format!("📌 {}\n\n", pin.description));
            }
            caption.push_str("📌 Pinterest");

            let mut rows: Vec<Vec<teloxide::types::InlineKeyboardButton>> = Vec::new();
            rows.push(vec![
                teloxide::types::InlineKeyboardButton::callback(
                    format!("👍 {}", tag_up),
                    format!("rate:up:{}", encode_cb(&pin.item.id)),
                ),
                teloxide::types::InlineKeyboardButton::callback(
                    format!("👎 {}", tag_down),
                    format!("rate:down:{}", encode_cb(&pin.item.id)),
                ),
            ]);
            if let Ok(pin_url) = pin.item.source_url.parse() {
                rows.push(vec![teloxide::types::InlineKeyboardButton::url(
                    "🔗 Открыть на Pinterest",
                    pin_url,
                )]);
            }
            let markup = teloxide::types::InlineKeyboardMarkup::new(rows);

            {
                let mut st = self.state.lock().unwrap();
                st.inline_item_cache.insert(
                    pin.item.id.clone(),
                    crate::models::bot_state::InlineItemInfo {
                        tag: query.clone(),
                        btn_text: "🔗 Открыть на Pinterest".to_string(),
                        btn_url: pin.item.source_url.clone(),
                    },
                );
            }

            let mut r = InlineQueryResultPhoto::new(pin.item.id.clone(), url, thumb)
                .caption(caption)
                .reply_markup(markup);
            r = r.title(if pin.description.is_empty() {
                "Pinterest".to_string()
            } else {
                pin.description.chars().take(100).collect()
            });
            results.push(r.into());
        }

        if results.is_empty() {
            let result = InlineQueryResultArticle::new(
                "pin-not-found",
                "😕 Ничего не найдено на Pinterest",
                InputMessageContent::Text(InputMessageContentText::new(format!(
                    "По запросу «{}» пины не найдены.",
                    query
                ))),
            );
            let _ = bot
                .answer_inline_query(inline_query.id.clone(), vec![result.into()])
                .cache_time(0)
                .is_personal(true)
                .await;
        } else {
            let _ = bot
                .answer_inline_query(inline_query.id.clone(), results)
                .cache_time(60)
                .is_personal(true)
                .await;
        }

        {
            let st = self.state.lock().unwrap();
            st.save();
        }

        self.stats_service.record_request(
            from_id,
            inline_query.from.username.as_deref(),
            &format!("{} --pin", query),
            !pins.is_empty(),
        );

        Ok(())
    }

    async fn handle_logs(&self, bot: &Bot, inline_query: InlineQuery) -> ResponseResult<()> {
        let from_id = inline_query.from.id.0 as i64;
        if !self.admin_ids.contains(&from_id) {
            let result = InlineQueryResultArticle::new(
                "no-access",
                "⛔ Нет доступа",
                InputMessageContent::Text(InputMessageContentText::new(
                    "У вас нет доступа к логам.",
                )),
            );
            let _ = bot
                .answer_inline_query(inline_query.id.clone(), vec![result.into()])
                .cache_time(0)
                .is_personal(true)
                .await;
            return Ok(());
        }

        let dashboard_text = self
            .stats_service
            .build_dashboard_text(from_id, None, None, None);
        let result = InlineQueryResultArticle::new(
            "logs-dashboard",
            "📋 Логи запросов",
            InputMessageContent::Text(
                InputMessageContentText::new(dashboard_text.clone())
                    .parse_mode(ParseMode::MarkdownV2),
            ),
        )
        .description("Последние 10 запросов");

        let send = bot
            .answer_inline_query(inline_query.id.clone(), vec![result.into()])
            .cache_time(10)
            .is_personal(true)
            .await;

        if send.is_err() {
            let fallback = InlineQueryResultArticle::new(
                "logs-dashboard",
                "📋 Логи запросов",
                InputMessageContent::Text(InputMessageContentText::new(dashboard_text)),
            )
            .description("Последние 10 запросов");
            let _ = bot
                .answer_inline_query(inline_query.id.clone(), vec![fallback.into()])
                .cache_time(10)
                .is_personal(true)
                .await;
        }
        Ok(())
    }

    /// Убирает из выдачи «битые» картинки: недоступные URL, HTML вместо картинки,
    /// обрезанные/нечитаемые файлы. Элементы с готовым Telegram file_id пропускаем.
    async fn filter_broken_images(&self, items: Vec<BingImageResult>) -> Vec<BingImageResult> {
        if items.is_empty() {
            return items;
        }

        let mut to_check: Vec<(usize, String)> = Vec::new();
        {
            let st = self.state.lock().unwrap();
            for (index, item) in items.iter().enumerate() {
                let has_file_id = st
                    .preview_cache
                    .get(&item.id)
                    .map(|file_id| !file_id.is_empty())
                    .unwrap_or(false)
                    || st
                        .watermark_file_ids
                        .get(&item.id)
                        .map(|file_id| !file_id.is_empty())
                        .unwrap_or(false);
                if !has_file_id {
                    to_check.push((index, item.url.clone()));
                }
            }
        }

        if to_check.is_empty() {
            return items;
        }

        let urls: Vec<String> = to_check.iter().map(|(_, url)| url.clone()).collect();
        let verdicts = crate::services::image_validator::check_many(
            &self.http_client,
            &urls,
            crate::services::image_validator::CONCURRENCY,
        )
        .await;

        let mut broken: HashSet<usize> = HashSet::new();
        for ((index, _), valid) in to_check.iter().zip(verdicts) {
            if !valid {
                broken.insert(*index);
            }
        }

        if !broken.is_empty() {
            crate::log!(
                "Filtered {} broken image(s) out of {}",
                broken.len(),
                items.len()
            );
        }

        items
            .into_iter()
            .enumerate()
            .filter(|(index, _)| !broken.contains(index))
            .map(|(_, item)| item)
            .collect()
    }

    fn build_proxy_image_url(&self, image_url: &str) -> String {
        if self.proxy_base_url.is_none() || !self.proxy_listener_started.load(Ordering::SeqCst) {
            return image_url.to_string();
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(image_url.as_bytes());
        format!(
            "{}{}",
            self.proxy_base_url.as_ref().unwrap(),
            urlencoding::encode(&b64)
        )
    }

    async fn get_or_upload_watermarked_photo_file_id(
        &self,
        bot: &Bot,
        item: &BingImageResult,
    ) -> Option<String> {
        let cache_chat_id = self.cache_chat_id?;

        {
            let st = self.state.lock().unwrap();
            if let Some(fid) = st.watermark_file_ids.get(&item.id) {
                if !fid.is_empty() {
                    return Some(fid.clone());
                }
            }
        }

        let _permit = self.watermark_upload_lock.acquire().await.ok()?;

        {
            let st = self.state.lock().unwrap();
            if let Some(fid) = st.watermark_file_ids.get(&item.id) {
                if !fid.is_empty() {
                    return Some(fid.clone());
                }
            }
        }

        let response = self
            .http_client
            .get(&item.url)
            .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36")
            .header("Accept", "image/avif,image/webp,image/apng,image/*,*/*;q=0.8")
            .send()
            .await
            .ok()?;

        if !response.status().is_success() {
            crate::log!(
                "Watermark cache download failed: {} {}",
                response.status().as_u16(),
                item.url
            );
            return None;
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_string())
            .unwrap_or_else(|| "application/octet-stream".to_string());

        if !content_type.to_lowercase().starts_with("image/") {
            crate::log!(
                "Watermark cache skipped non-image content-type '{}': {}",
                content_type,
                item.url
            );
            return None;
        }

        let bytes = response.bytes().await.ok()?.to_vec();
        let watermark_text = {
            let st = self.state.lock().unwrap();
            st.watermark_text.clone()
        };
        let result = self.watermark_service.apply_watermark_or_original(
            &bytes,
            &content_type,
            &watermark_text,
        );
        if !result.is_watermarked {
            crate::log!("Watermark cache skipped unsupported image: {}", item.url);
            return None;
        }

        let input =
            teloxide::types::InputFile::memory(result.bytes).file_name(format!("{}.jpg", item.id));
        let sent = bot
            .send_photo(ChatId(cache_chat_id), input)
            .disable_notification(true)
            .await
            .ok()?;

        let file_id = sent.photo().and_then(|photos| {
            photos
                .iter()
                .max_by_key(|p| p.width as u32 * p.height as u32)
                .map(|p| p.file.id.clone())
        });

        let file_id = match file_id {
            Some(f) if !f.is_empty() => f,
            _ => {
                crate::log!(
                    "Watermark cache upload did not return photo file_id: {}",
                    item.url
                );
                return None;
            }
        };

        {
            let mut st = self.state.lock().unwrap();
            st.watermark_file_ids
                .insert(item.id.clone(), file_id.clone());
            st.save();
        }
        Some(file_id)
    }
}

fn source_markup(
    item: &BingImageResult,
    up: i32,
    down: i32,
) -> teloxide::types::InlineKeyboardMarkup {
    crate::helpers::telegram_ui_helper::inline_markup_with_rating(item, &item.id, up, down)
}

fn encode_cb(id: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(id.as_bytes())
}

#[allow(unused_imports)]
use escape_markdown_v2 as _esc;
