--[[
    Velikiarbyz — инлайн-бот поиска картинок в Bing.

    Использование в любом чате:  @botname коты   → появляется сетка картинок,
    а при прокрутке Telegram сам просит у бота следующую страницу (offset).

    Запуск: ./scripts/run.sh   (токен в .env, см. .env.example)
]]

local SCRIPT_DIR = (debug.getinfo(1, 'S').source:sub(2):match('^(.*)[/\\]') or '.')
local BOT_DIR = SCRIPT_DIR:match('^(.*)[/\\]core$') or (SCRIPT_DIR == 'core' and '.' or SCRIPT_DIR)

package.path = table.concat({
    BOT_DIR .. '/?.lua',
    BOT_DIR .. '/?/init.lua',
    package.path,
}, ';')

--- мини-читалка .env: KEY=VALUE, # — комментарий, кавычки снимаются.
local function load_env(path)
    local env = {}
    local file = io.open(path, 'r')
    if not file then
        return env
    end
    for raw_line in file:lines() do
        local line = raw_line:gsub('\r$', '')
        if line:match('^%s*[^#%s].*=') then
            local key, value = line:match('^%s*([%w_]+)%s*=%s*(.-)%s*$')
            if key and value ~= '' then
                value = value:gsub('^"(.*)"$', '%1'):gsub("^'(.*)'$", '%1')
                env[key] = value
            end
        end
    end
    file:close()
    return env
end

local dotenv = load_env(BOT_DIR .. '/.env')

local function setting(key, default)
    return os.getenv(key) or dotenv[key] or default
end

local log = require('lib.log')
log.set_file(setting('BOT_LOG_FILE', BOT_DIR .. '/bot.log'))

local token = setting('BOT_TOKEN')
if not token then
    log.error('Не задан BOT_TOKEN. Скопируйте .env.example в .env и впишите токен от @BotFather.')
    os.exit(1)
end

local telegram = require('telegram-bot-lua')
local Bing = require('lib.bing')

local api = telegram.configure(token, setting('BOT_DEBUG') == '1')

local PER_PAGE = tonumber(setting('RESULTS_PER_PAGE', '35'))
local CACHE_TTL = tonumber(setting('BING_CACHE_TTL', '300'))
local CACHE_TIME = tonumber(setting('TELEGRAM_CACHE_TIME', '60'))
local SAFE_SEARCH = setting('BING_SAFE_SEARCH', 'off')

local bing = Bing.new({
    per_page = PER_PAGE,
    cache_ttl = CACHE_TTL,
    safe_search = (SAFE_SEARCH ~= '' and SAFE_SEARCH) or nil,
    photo_mode = setting('BING_PHOTO_MODE', 'orig'),
})

log.info('Запущен @%s (id %s), %d результатов на страницу',
    tostring(api.info and api.info.username or '?'),
    tostring(api.info and api.info.id or '?'), PER_PAGE)

-------------------------------------------------------------------------------
-- helpers
-------------------------------------------------------------------------------

local function bot_username()
    return api.info and api.info.username or 'bot'
end

local function trim(text)
    return (text:gsub('^%s+', ''):gsub('%s+$', ''))
end

--- статья-подсказка: единственный результат для пустого/неудачного запроса.
local function hint_result(id, title, description, message_text)
    return api.inline_result()
        :type('article')
        :id(id)
        :title(title)
        :description(description)
        :input_message_content(api.input_text_message_content(message_text))
end

--- картинка/гифка как инлайн-результат: без подписи и без кнопок.
local function media_result(item)
    if item.kind == 'gif' or item.kind == 'mpeg4' then
        local result = api.inline_result()
            :type(item.kind == 'gif' and 'gif' or 'mpeg4_gif')
            :id(item.id)
            :thumbnail_url(item.thumb_url)

        if item.kind == 'gif' then
            result:gif_url(item.orig_url)
        else
            result:mpeg4_url(item.orig_url)
        end
        -- билдер знает только thumbnail_url, а Bot API ждёт thumb_url
        result.thumb_url = item.thumb_url
        return result
    end

    local result = api.inline_result()
        :type('photo')
        :id(item.id)
        :photo_url(item.photo_url)
        :thumbnail_url(item.thumb_url)

    result.thumb_url = item.thumb_url
    return result
end

local function help_text()
    return table.concat({
        '🖼 <b>Velikiarbyz</b> — поиск картинок в Bing прямо из любого чата.',
        '',
        'Как пользоваться: наберите в поле ввода <code>@' .. bot_username() .. ' коты</code>',
        'и отправьте запрос. Дальше просто листайте — новые картинки подгрузятся сами.',
        '',
        'Нужны гифки — добавьте флаг: <code>@' .. bot_username() .. ' --gif коты</code>',
        '(без флага гифки в выдачу не попадают).',
        '',
        'Работает в личке, в группах и в каналах (если у бота есть право писать).',
    }, '\n')
end

-------------------------------------------------------------------------------
-- messages
-------------------------------------------------------------------------------

function api.on_message(message)
    if not message.text then
        return
    end
    local command = message.text:match('^/([%w_]+)')
    if command == 'start' or command == 'help' then
        api.send_message(message.chat.id, help_text(), {
            parse_mode = 'HTML',
            reply_markup = api.inline_keyboard():row(
                api.row():switch_inline_query_current_chat_button('🔍 Попробовать', 'коты')
            ),
        })
    end
end

-------------------------------------------------------------------------------
-- inline
-------------------------------------------------------------------------------

--- разобрать запрос: флаг --gif переключает выдачу на анимированные.
local GIF_FLAGS = { '--gif', '-gif', '—gif', '–gif' }

local function parse_inline_query(raw)
    local text = trim(raw or '')
    for _, flag in ipairs(GIF_FLAGS) do
        local flag_length = #flag
        if text:sub(1, flag_length):lower() == flag then
            local rest = text:sub(flag_length + 1)
            if rest == '' or rest:match('^%s') then
                return trim(rest), 'gif'
            end
        end
    end
    for _, flag in ipairs(GIF_FLAGS) do
        local flag_start = #text - #flag + 1
        if flag_start > 0 and text:sub(flag_start):lower() == flag then
            local rest = text:sub(1, flag_start - 1)
            if rest == '' or rest:match('%s$') then
                return trim(rest), 'gif'
            end
        end
    end
    return text, 'photo'
end

function api.on_inline_query(inline_query)
    local query, mode = parse_inline_query(inline_query.query)
    local page = tonumber(inline_query.offset or '') or 1
    if page < 1 then
        page = 1
    end

    if query == '' then
        api.answer_inline_query(inline_query.id, {
            hint_result(
                'hint',
                '🔍 Поиск картинок в Bing',
                'Введите запрос, например: коты · --gif коты',
                'Чтобы искать, наберите @' .. bot_username() .. ' и запрос в любом чате.'
            ),
        }, {
            cache_time = 0,
            is_personal = true,
        })
        return
    end

    local started = os.time()
    local items, has_more, from_cache = bing:search(query, page, mode)

    local results = {}
    for _, item in ipairs(items) do
        results[#results + 1] = media_result(item)
    end

    if #results == 0 then
        local kind = mode == 'gif' and 'гифок' or 'картинок'
        results[1] = hint_result(
            'empty',
            'Ничего не нашлось',
            'Попробуйте другой запрос',
            string.format('По запросу «%s» %s не нашлось. Попробуйте сформулировать иначе.', query, kind)
        )
        has_more = false
    end

    local success, err = api.answer_inline_query(inline_query.id, results, {
        cache_time = CACHE_TIME,
        is_personal = true,
        next_offset = has_more and tostring(page + 1) or '',
    })

    if success then
        log.info('inline "%s" mode=%s page=%d results=%d more=%s cache=%s %ds',
            query, mode, page, #results, tostring(has_more), tostring(from_cache), os.time() - started)
    else
        local reason = type(err) == 'table' and (err.description or err.body) or tostring(err)
        log.warn('answer_inline_query failed for "%s": %s', query, tostring(reason))
    end
end

function api.on_chosen_inline_result(chosen)
    log.info('chosen "%s" result=%s by %s',
        tostring(chosen.query), tostring(chosen.result_id),
        tostring(chosen.from and chosen.from.id))
end

-------------------------------------------------------------------------------
-- run
-------------------------------------------------------------------------------

api.run({ timeout = 60 })
