--[[
    lib/bing.lua — скрейпер картинок Bing без API-ключа.

    Bing отдаёт результаты картинок не в самой странице поиска (она теперь
    рисуется на JS), а во фрагменте /images/async. Каждый результат лежит
    в атрибуте m="{...}" — это JSON с полями murl (оригинал), turl (превью
    с CDN Bing), purl (страница-источник) и t (тайтл).

    Модуль умеет:
      * держать cookie-сессию (иногда Bing без неё отдаёт пустую заглушку);
      * кэшировать страницы выдачи на N секунд, чтобы листание в инлайне
        не долбило Bing заново;
      * убирать повторы между страницами (Bing любит их подмешивать).
]]

local copas_http = require('copas.http')
local https = require('ssl.https')
local ltn12 = require('ltn12')
local json = require('dkjson')

-- таймаут задаём per-request: глобальные TIMEOUT у copas.http/ssl.https общие
-- с telegram-bot-lua и ломают long-polling (getUpdates ходит с timeout=60).
local BING_TIMEOUT = tonumber(os.getenv('BING_HTTP_TIMEOUT') or '8')

local has_socket, socket = pcall(require, 'socket')

--- монотонное время (секунды) для дедлайнов; os.clock тут не годится.
local function now()
    if has_socket and socket.gettime then
        return socket.gettime()
    end
    return os.time()
end

local UA = table.concat({
    'Mozilla/5.0 (Windows NT 10.0; Win64; x64)',
    'AppleWebKit/537.36 (KHTML, like Gecko)',
    'Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0',
}, ' ')

local ENTITIES = {
    ['quot'] = '"',
    ['apos'] = "'",
    ['amp'] = '&',
    ['lt'] = '<',
    ['gt'] = '>',
    ['nbsp'] = ' ',
    ['#39'] = "'",
    ['#x27'] = "'",
}

local function utf8_char(code)
    if code < 0x80 then
        return string.char(code)
    elseif code < 0x800 then
        return string.char(0xC0 + math.floor(code / 0x40), 0x80 + code % 0x40)
    elseif code < 0x10000 then
        return string.char(
            0xE0 + math.floor(code / 0x1000),
            0x80 + math.floor(code / 0x40) % 0x40,
            0x80 + code % 0x40
        )
    end
    return string.char(
        0xF0 + math.floor(code / 0x40000),
        0x80 + math.floor(code / 0x1000) % 0x40,
        0x80 + math.floor(code / 0x40) % 0x40,
        0x80 + code % 0x40
    )
end

--- декодировать HTML-сущности в строке.
local function unescape_html(str)
    str = str:gsub('&#x(%x+);', function(hex)
        return utf8_char(tonumber(hex, 16) or 63)
    end)
    str = str:gsub('&#(%d+);', function(dec)
        return utf8_char(tonumber(dec) or 63)
    end)
    return (str:gsub('&([#%w]+);', function(name)
        return ENTITIES[name] or ('&' .. name .. ';')
    end))
end

--- percent-encode строки для query-параметра (работает побайтово, utf-8 ок).
local function urlencode(str)
    return (str:gsub('[^%w%-%._~]', function(c)
        return string.format('%%%02X', c:byte())
    end))
end

--- короткий детерминированный id для результатов без md5.
local function short_hash(str)
    local h = 5381
    for i = 1, #str do
        h = (h * 33 + str:byte(i)) % 4294967296
    end
    return string.format('%08x', h)
end

--- Telegram надёжно принимает как фото только jpg/png; для webp/gif и прочего
--- берём превью с CDN Bing (оно всегда jpeg).
local function photo_friendly(url)
    local path = url:gsub('[%?#].*$', ''):lower()
    return path:match('%.jpe?g$') ~= nil or path:match('%.png$') ~= nil
end

--- тип медиа по расширению оригинала: gif/mp4 уходят в инлайн как анимации.
local function media_kind(url)
    local path = url:gsub('[%?#].*$', ''):lower()
    if path:match('%.gif$') then
        return 'gif'
    elseif path:match('%.mp4$') then
        return 'mpeg4'
    end
    return 'photo'
end

local function header_value(headers, name)
    if not headers then return nil end
    local want = name:lower()
    for k, v in pairs(headers) do
        if tostring(k):lower() == want then
            return v
        end
    end
    return nil
end

--- один GET-запрос; возвращает body, code, headers.
-- внутри copas-корутины (обычный режим бота) запрос не блокирует остальные
-- апдейты; в синхронном режиме падаем на обычный blocking-клиент.
local function fetch(url, headers)
    local chunks = {}
    local co, is_main = coroutine.running()
    local in_coroutine = co ~= nil and is_main ~= true
    local request = in_coroutine and copas_http.request or https.request
    local restore_timeout
    if not in_coroutine then
        -- blocking-клиент не умеет per-request timeout, поэтому подменяем глобальный
        -- только на время запроса и возвращаем как было (иначе страдает polling)
        restore_timeout = https.TIMEOUT
        https.TIMEOUT = BING_TIMEOUT
    end
    local ok, code, rhdrs = request({
        url = url,
        method = 'GET',
        headers = headers,
        timeout = BING_TIMEOUT,
        sink = ltn12.sink.table(chunks),
    })
    if restore_timeout ~= nil then
        https.TIMEOUT = restore_timeout
    end
    if not ok then
        return nil, tostring(code)
    end
    return table.concat(chunks), code, rhdrs
end

--- пауза, не блокирующая остальные апдейты (внутри copas).
local function pause(seconds)
    local co, is_main = coroutine.running()
    if co and not is_main then
        local ok, copas = pcall(require, 'copas')
        if ok and copas.sleep then
            copas.sleep(seconds)
            return
        end
    end
    local ok, socket = pcall(require, 'socket')
    if ok and socket.sleep then
        socket.sleep(seconds)
    end
end

local function parse_set_cookie(value, jar)
    local values = type(value) == 'table' and value or { value }
    for _, hdr in ipairs(values) do
        if type(hdr) == 'string' then
            -- expires содержит запятую, из-за которой наивный split ломается
            hdr = hdr:gsub(';%s*[Ee]xpires=[^,]*,%s*[^;]*', '')
            for part in hdr:gmatch('[^,]+') do
                local name, val = part:match('^%s*([%w_%-%.]+)=([^;]*)')
                if name and val and val ~= '' then
                    jar[name] = val
                end
            end
        end
    end
end

local Bing = {}
Bing.__index = Bing

--- создать клиент поиска.
-- @param opts table: per_page, cache_ttl, safe_search ('off'|'moderate'|'strict'), photo_mode ('orig'|'thumb')
function Bing.new(opts)
    opts = opts or {}
    return setmetatable({
        per_page = math.max(1, math.min(35, tonumber(opts.per_page) or 35)),
        cache_ttl = tonumber(opts.cache_ttl) or 300,
        safe_search = opts.safe_search,
        photo_mode = opts.photo_mode == 'thumb' and 'thumb' or 'orig',
        jar = {},
        jar_time = 0,
        cache = {},
    }, Bing)
end

--- вписать ADLT=... в cookie SRCHHPGUSR, сохранив остальные её поля.
-- Bing игнорирует query-параметр adlt, если в этой cookie не выставлен ADLT.
local function with_adlt(existing, value)
    local parts, updated = {}, false
    if type(existing) == 'string' then
        for part in existing:gmatch('[^&]+') do
            if part:match('^ADLT=') then
                parts[#parts + 1] = 'ADLT=' .. value
                updated = true
            else
                parts[#parts + 1] = part
            end
        end
    end
    if not updated then
        parts[#parts + 1] = 'ADLT=' .. value
    end
    return table.concat(parts, '&')
end

function Bing:_cookie_header()
    local parts = {}
    for name, value in pairs(self.jar) do
        parts[#parts + 1] = name .. '=' .. value
    end
    return table.concat(parts, '; ')
end

--- получить cookies с главной Bing (нужны не всегда, но заметно снижают шанс пустой выдачи).
function Bing:_warmup()
    local body, _, hdrs = fetch('https://www.bing.com/?FORM=Z9FD1', {
        ['User-Agent'] = UA,
        ['Accept'] = 'text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8',
        ['Accept-Language'] = 'en-US,en;q=0.9',
    })
    if body then
        parse_set_cookie(header_value(hdrs, 'set-cookie'), self.jar)
        self.jar_time = os.time()
    end
    return next(self.jar) ~= nil
end

--- запросить фрагмент выдачи.
-- mode = 'gif' просит у Bing только анимированные, 'photo' — обычную выдачу.
function Bing:_async(query, first, count, mode)
    local q = urlencode(query)
    local url = string.format(
        'https://www.bing.com/images/async?q=%s&first=%d&count=%d&mmasync=1',
        q, first, count
    )
    if mode == 'gif' then
        url = url .. '&qft=%2Bfilterui%3Aphoto-animatedgif'
    end
    if self.safe_search then
        local adlt = tostring(self.safe_search):lower()
        url = url .. '&adlt=' .. adlt
        -- сам по себе ?adlt=off Bing часто игнорирует: фильтр реально
        -- снимается только cookie SRCHHPGUSR с ADLT=OFF.
        self.jar['SRCHHPGUSR'] = with_adlt(self.jar['SRCHHPGUSR'], adlt:upper())
    end
    local headers = {
        ['User-Agent'] = UA,
        ['Accept'] = '*/*',
        ['Accept-Language'] = 'en-US,en;q=0.9',
        ['Referer'] = 'https://www.bing.com/images/search?q=' .. q,
        ['X-Requested-With'] = 'XMLHttpRequest',
    }
    local cookie = self:_cookie_header()
    if cookie ~= '' then
        headers['Cookie'] = cookie
    end
    return fetch(url, headers)
end

--- разобрать HTML-фрагмент в список картинок.
-- mode = 'gif' оставляет только .gif, 'photo' — только статичные.
function Bing:_parse(html, mode)
    local want_gif = mode == 'gif'
    local items, seen = {}, {}
    for raw in html:gmatch('m="([^"]*)"') do
        local decoded = unescape_html(raw)
        if decoded:sub(1, 1) == '{' then
            local obj = json.decode(decoded)
            local murl = type(obj) == 'table' and obj.murl or nil
            local turl = type(obj) == 'table' and obj.turl or nil
            if type(murl) == 'string' and type(turl) == 'string'
                and murl:match('^https?://') and turl:match('^https?://')
                and not murl:lower():match('%.svg[%?#]?') then
                local kind = media_kind(murl)
                local key = tostring(obj.md5 or short_hash(murl))
                if not seen[key] and (want_gif and kind == 'gif' or not want_gif and kind == 'photo') then
                    seen[key] = true
                    local title = (obj.t or obj.desc or murl):gsub('%s+', ' ')
                    local photo = (self.photo_mode == 'orig' and photo_friendly(murl)) and murl or turl
                    items[#items + 1] = {
                        id = key,
                        kind = kind,
                        title = title,
                        page_url = type(obj.purl) == 'string' and obj.purl or nil,
                        orig_url = murl,
                        thumb_url = turl,
                        photo_url = photo,
                    }
                end
            end
        end
    end
    return items, #items
end

function Bing:_cache_key(query, page, mode)
    return query:lower() .. '#' .. mode .. '#' .. page
end

--- страницы, которые уже показывали по этому запросу (для дедупликации).
function Bing:_seen_on_previous_pages(query, page, mode)
    local seen = {}
    for p = 1, page - 1 do
        local entry = self.cache[self:_cache_key(query, p, mode)]
        if entry and os.time() - entry.t <= self.cache_ttl then
            for _, item in ipairs(entry.items) do
                seen[item.id] = true
            end
        end
    end
    return seen
end

function Bing:_cache_store(key, items, has_more)
    self.cache[key] = { t = os.time(), items = items, has_more = has_more }
    local n = 0
    for _ in pairs(self.cache) do n = n + 1 end
    if n > 400 then
        local now = os.time()
        for k, entry in pairs(self.cache) do
            if now - entry.t > self.cache_ttl then
                self.cache[k] = nil
            end
        end
    end
end

--- поиск картинок.
-- @param query string запрос
-- @param page number номер страницы, с 1
-- @param mode string 'photo' (по умолчанию) или 'gif'
-- @return table список картинок, boolean есть ли следующая страница, boolean из кэша
function Bing:search(query, page, mode)
    page = math.max(1, tonumber(page) or 1)
    mode = mode == 'gif' and 'gif' or 'photo'
    local key = self:_cache_key(query, page, mode)
    local entry = self.cache[key]
    if entry and os.time() - entry.t <= self.cache_ttl then
        return entry.items, entry.has_more, true
    end

    if next(self.jar) == nil or os.time() - self.jar_time > 1800 then
        self:_warmup()
    end

    local started = now()
    local first = (page - 1) * self.per_page + 1
    local body = self:_async(query, first, self.per_page, mode)
    local items, raw_count = {}, 0
    if body then
        items, raw_count = self:_parse(body, mode)
    end

    -- пустая или подозрительно короткая выдача = протухшая сессия либо
    -- троттлинг Bing. Но инлайн-запрос надо успеть закрыть за ~10 секунд,
    -- поэтому повторяем только если ещё есть запас по времени.
    if raw_count < 10 and now() - started < 2.5 then
        self:_warmup()
        pause(0.4)
        body = self:_async(query, first, self.per_page, mode)
        if body then
            items, raw_count = self:_parse(body, mode)
        end
    end

    if page > 1 and #items > 0 then
        local seen = self:_seen_on_previous_pages(query, page, mode)
        local filtered = {}
        for _, item in ipairs(items) do
            if not seen[item.id] then
                filtered[#filtered + 1] = item
            end
        end
        items = filtered
    end

    local has_more = raw_count > 0 and #items > 0 and page < (self.max_pages or 50)
    self:_cache_store(key, items, has_more)
    return items, has_more, false
end

return Bing
