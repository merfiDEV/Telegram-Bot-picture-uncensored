--[[
    lib/log.lua — простой лог в stdout и файл.
]]

local M = { path = nil }

function M.set_file(path)
    M.path = path
end

local function timestamp()
    return os.date('%Y-%m-%d %H:%M:%S')
end

local function emit(level, fmt, ...)
    local message = fmt
    if select('#', ...) > 0 then
        local ok, formatted = pcall(string.format, fmt, ...)
        message = ok and formatted or table.concat({ fmt, ... }, ' ')
    end
    local line = string.format('[%s] %-5s %s', timestamp(), level, tostring(message))
    print(line)
    if M.path then
        local file = io.open(M.path, 'a')
        if file then
            file:write(line, '\n')
            file:close()
        end
    end
end

function M.info(fmt, ...)
    emit('INFO', fmt, ...)
end

function M.warn(fmt, ...)
    emit('WARN', fmt, ...)
end

function M.error(fmt, ...)
    emit('ERROR', fmt, ...)
end

return M
