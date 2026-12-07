//! Проверка картинок на «битость» перед выдачей в результатах поиска.
//!
//! Поисковики регулярно возвращают ссылки, которые уже мертвы или отдают не
//! картинку, а HTML-страницу/заглушку. Telegram в таком случае показывает
//! «битую» картинку. Здесь мы быстро (Range-запросом, первые ~128 КБ) проверяем:
//!   * HTTP-статус;
//!   * Content-Type (не text/html и т.п.);
//!   * сигнатуру формата (JPEG/PNG/GIF/WebP/BMP/TIFF/ICO/AVIF);
//!   * размер файла;
//!   * что заголовок реально декодируется Skia (валидные размеры);
//!   * для небольших целиком скачанных файлов — наличие завершающего маркера
//!     (JPEG EOI, PNG IEND, GIF trailer, размер RIFF у WebP), чтобы отсечь
//!     обрезанные файлы.
//!
//! Результаты кешируются в памяти: валидные — на 15 минут, битые — на минуту,
//! чтобы не дёргать один и тот же URL на каждый запрос.

use futures::stream::{self, StreamExt};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36";

/// Сколько байт запрашиваем у источника для проверки.
const PROBE_BYTES: usize = 128 * 1024;
/// Файлы меньше этого размера считаем заглушками/иконками.
const MIN_FILE_SIZE: u64 = 200;
const MIN_DIMENSION: i32 = 3;
const MAX_DIMENSION: i32 = 20_000;
/// Общий таймаут на проверку одного URL.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Общий бюджет на проверку всей пачки ссылок в одном запросе.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(6);
const VALID_TTL: Duration = Duration::from_secs(15 * 60);
const INVALID_TTL: Duration = Duration::from_secs(60);
const CACHE_LIMIT: usize = 4096;
/// Параллельных проверок по умолчанию.
pub const CONCURRENCY: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Jpeg,
    Png,
    Gif,
    WebP,
    Bmp,
    Tiff,
    Ico,
    Avif,
}

#[derive(Clone, Copy)]
struct CacheEntry {
    valid: bool,
    expires_at: Instant,
}

fn cache() -> &'static Mutex<HashMap<String, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached(url: &str) -> Option<bool> {
    let mut map = cache().lock().unwrap();
    match map.get(url) {
        Some(entry) if entry.expires_at > Instant::now() => Some(entry.valid),
        Some(_) => {
            map.remove(url);
            None
        }
        None => None,
    }
}

fn remember(url: &str, valid: bool) {
    let mut map = cache().lock().unwrap();
    if map.len() >= CACHE_LIMIT {
        let now = Instant::now();
        map.retain(|_, entry| entry.expires_at > now);
        if map.len() >= CACHE_LIMIT {
            map.clear();
        }
    }
    let ttl = if valid { VALID_TTL } else { INVALID_TTL };
    map.insert(
        url.to_string(),
        CacheEntry {
            valid,
            expires_at: Instant::now() + ttl,
        },
    );
}

/// Проверяет один URL. `true` — картинка живая и пригодна для выдачи.
pub async fn is_downloadable_image(client: &reqwest::Client, url: &str) -> bool {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return false;
    }
    if let Some(known) = cached(url) {
        return known;
    }

    let valid = matches!(
        tokio::time::timeout(PROBE_TIMEOUT, probe_image(client, url)).await,
        Ok(true)
    );
    remember(url, valid);
    valid
}

/// Параллельно проверяет список URL, возвращает вердикты в исходном порядке.
pub async fn check_many(
    client: &reqwest::Client,
    urls: &[String],
    concurrency: usize,
) -> Vec<bool> {
    if urls.is_empty() {
        return Vec::new();
    }

    let client = client.clone();
    let mut checks = stream::iter(urls.iter().cloned().enumerate())
        .map(|(index, url)| {
            let client = client.clone();
            async move { (index, is_downloadable_image(&client, &url).await) }
        })
        .buffer_unordered(concurrency.max(1));

    let deadline = tokio::time::Instant::now() + TOTAL_TIMEOUT;
    let mut verdicts = vec![true; urls.len()];
    loop {
        match tokio::time::timeout_at(deadline, checks.next()).await {
            Ok(Some((index, valid))) => verdicts[index] = valid,
            // Проверки закончились или вышли в общий бюджет времени: непроверенные
            // ссылки считаем рабочими, чтобы не терять результаты из-за медленных хостов.
            _ => break,
        }
    }
    verdicts
}

/// Фильтрует произвольные элементы по URL, который отдаёт `url_of`.
pub async fn filter_items<T, F>(
    client: &reqwest::Client,
    items: Vec<T>,
    url_of: F,
    concurrency: usize,
) -> Vec<T>
where
    F: Fn(&T) -> &str,
{
    if items.is_empty() {
        return items;
    }
    let urls: Vec<String> = items.iter().map(|item| url_of(item).to_string()).collect();
    let verdicts = check_many(client, &urls, concurrency).await;
    items
        .into_iter()
        .zip(verdicts)
        .filter_map(|(item, valid)| valid.then_some(item))
        .collect()
}

/// Быстрая синхронная проверка уже скачанных байт (используется прокси).
pub fn looks_like_image(bytes: &[u8]) -> bool {
    sniff_image_format(bytes).is_some()
}

pub fn sniff_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(ImageFormat::Png);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(ImageFormat::Gif);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(ImageFormat::WebP);
    }
    if bytes.starts_with(b"BM") {
        return Some(ImageFormat::Bmp);
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return Some(ImageFormat::Tiff);
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some(ImageFormat::Ico);
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        if brand == &b"avif"[..]
            || brand == &b"avis"[..]
            || brand == &b"heic"[..]
            || brand == &b"heix"[..]
            || brand == &b"hevc"[..]
            || brand == &b"hevx"[..]
            || brand == &b"mif1"[..]
            || brand == &b"msf1"[..]
        {
            return Some(ImageFormat::Avif);
        }
    }
    None
}

async fn probe_image(client: &reqwest::Client, url: &str) -> bool {
    let mut response = match client
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header(
            "Accept",
            "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8",
        )
        .header("Range", format!("bytes=0-{}", PROBE_BYTES - 1))
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return false,
    };

    if !response.status().is_success() {
        return false;
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or(value)
                .trim()
                .to_lowercase()
        })
        .unwrap_or_default();

    if !content_type.is_empty()
        && !content_type.starts_with("image/")
        && !content_type.starts_with("application/octet-stream")
        && !content_type.starts_with("binary/octet-stream")
    {
        return false;
    }

    let total_size = response_total_size(&response);
    if let Some(total) = total_size {
        if total < MIN_FILE_SIZE {
            return false;
        }
    }

    let mut body: Vec<u8> = Vec::with_capacity(PROBE_BYTES);
    while body.len() < PROBE_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let take = (PROBE_BYTES - body.len()).min(chunk.len());
                body.extend_from_slice(&chunk[..take]);
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }

    if body.len() < 8 {
        return false;
    }

    let format = match sniff_image_format(&body) {
        Some(format) => format,
        None => return false,
    };

    let full_payload = total_size
        .map(|total| total == body.len() as u64)
        .unwrap_or(false);
    if full_payload && !has_valid_trailer(&body, format) {
        return false;
    }

    match decoded_dimensions(&body) {
        Some((width, height)) => {
            width >= MIN_DIMENSION
                && height >= MIN_DIMENSION
                && width <= MAX_DIMENSION
                && height <= MAX_DIMENSION
        }
        // Если Skia не смогла разобрать заголовок (например, большие EXIF/ICC
        // у JPEG вышли за пределы запрошенного куска) — не отбрасываем файл,
        // но только для заведомо известных форматов с image/* content-type.
        None => {
            matches!(
                format,
                ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Gif | ImageFormat::WebP
            ) && content_type.starts_with("image/")
        }
    }
}

fn response_total_size(response: &reqwest::Response) -> Option<u64> {
    if let Some(content_range) = response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
    {
        // "bytes 0-131071/123456": берём полный размер после '/'.
        return content_range
            .rsplit('/')
            .next()
            .and_then(|total| total.trim().parse::<u64>().ok());
    }
    response.content_length()
}

fn has_valid_trailer(bytes: &[u8], format: ImageFormat) -> bool {
    match format {
        ImageFormat::Jpeg => {
            let start = bytes.len().saturating_sub(256);
            bytes[start..]
                .windows(2)
                .any(|pair| pair[0] == 0xFF && pair[1] == 0xD9)
        }
        ImageFormat::Png => {
            bytes.len() >= 12
                && &bytes[bytes.len() - 12..bytes.len() - 8] == b"\0\0\0\0"
                && &bytes[bytes.len() - 8..bytes.len() - 4] == b"IEND"
        }
        ImageFormat::Gif => bytes.last() == Some(&0x3B),
        ImageFormat::WebP => {
            if bytes.len() < 8 {
                return false;
            }
            let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as u64;
            riff_size + 8 == bytes.len() as u64
        }
        _ => true,
    }
}

fn decoded_dimensions(bytes: &[u8]) -> Option<(i32, i32)> {
    let data = skia_safe::Data::new_copy(bytes);
    let image = skia_safe::Image::from_encoded(data)?;
    let (width, height) = (image.width(), image.height());
    if width > 0 && height > 0 {
        Some((width, height))
    } else {
        None
    }
}
