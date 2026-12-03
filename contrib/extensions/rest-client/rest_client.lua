-- REST Client (#147) — a Postman-like HTTP request builder bundled as a
-- vimcode extension.
--
-- Entirely `vimcode.*`/`ui.*` Lua: no extension-specific Rust. One
-- `ui.widget(kind, props)` per panel, each opened as an editor-area tab (or,
-- for the Request view's own "Response" button, a bottom-panel dock) via
-- `vimcode.ui.open(tree, {placement = ...})`, driven by its own
-- `:RestClient*` command (or a navigation button inside the Request panel):
--
--   rest_client:request      — URL, method, body, Headers/Params add
--                               fields, Send, Status, navigation
--                               (`form`).
--   rest_client:headers      -- added headers, read-only (`data_table`).
--   rest_client:params       -- added query params, read-only (`data_table`).
--   rest_client:response     -- pretty-printed response body (`text_display`).
--   rest_client:history      -- past requests, newest first (`list`).
--   rest_client:collections  -- saved requests (`tree`).
--   rest_client:env          -- `{{name}}` substitution variables (`form`).
--
-- `quadraui`'s `data_table` has no cell-edit event, so (unlike the old
-- declarative-view API this extension used before) Headers/Params are not
-- edited in place: a header/param is typed into its own dedicated Key/Value
-- fields on the Request hub and added with a button, and the Headers/Params
-- views themselves only ever display the result, read-only.
--
-- A `vimcode.ui.open` view's name is minted fresh every call (never reused),
-- so every navigation button/command below opens a brand new tab — there is
-- no "switch to the already-open tab" behaviour to preserve. What *is*
-- shared across every open is the underlying `ui.widget` id: each panel
-- below is rebuilt (re-`ui.widget`-upserted) under the same id on every
-- state change, so a tab that is still open when the state changes repaints
-- with the fresh content on its very next frame with no explicit refresh
-- call needed.
--
-- Persistence (`vimcode.storage`, global scope — not `{workspace = true}`,
-- so history/environment survive regardless of which directory vimcode was
-- started in) covers `history`, `collections` and `env_vars`. Every one of
-- them is reloaded at the top of this file, so a fresh load (a real
-- `:Plugin reload`, or vimcode restarting) picks up whatever the previous
-- load last wrote.

local method_options = { "GET", "POST", "PUT", "DELETE", "PATCH" }

local function method_index(m)
    for i, opt in ipairs(method_options) do
        if opt == m then
            return i - 1
        end
    end
    return 0
end

-- ── Persisted state ─────────────────────────────────────────────────────

local function load_stored(key, default)
    local ok, value = pcall(vimcode.storage.get, key)
    if ok and value ~= nil then
        return value
    end
    return default
end

local history = load_stored("history", {})
local collections = load_stored("collections", {})
local env_vars = load_stored("env_vars", {})

local function persist(key, value)
    pcall(vimcode.storage.set, key, value)
end

-- ── In-memory (not persisted) request-builder state ────────────────────

local current = { method = "GET", url = "", body = "" }
local headers_rows = {}
local params_rows = {}
-- The Request hub's own Headers/Params "add a row" fields — cleared once
-- their row is added, never persisted (the added row itself is what's kept,
-- in `headers_rows`/`params_rows` above).
local draft = { header_key = "", header_value = "", param_key = "", param_value = "" }
local status_text = "idle"
local response_pretty = ""
local response_headers = {}

-- ── Widget ids ───────────────────────────────────────────────────────────

local REQUEST_ID = "rest_client:request"
local HEADERS_ID = "rest_client:headers"
local PARAMS_ID = "rest_client:params"
local RESPONSE_ID = "rest_client:response"
local HISTORY_ID = "rest_client:history"
local COLLECTIONS_ID = "rest_client:collections"
local ENV_ID = "rest_client:env"

-- Forward-declared so every render function can call every other one
-- (e.g. `do_send` re-rendering the Response/History views, a button handler
-- re-rendering the view its own Add button fills) regardless of definition
-- order below.
local render_request, render_headers, render_params, render_response
local render_history, render_collections, render_env

-- ── Helpers ──────────────────────────────────────────────────────────────

-- `{{name}}` substitution against `env_vars`. An unknown variable is left
-- verbatim (rather than silently becoming empty) so a typo is visible in
-- the request that actually went out. Names are restricted to `[%w_]`
-- (alphanumeric/underscore, matching the Environment view's `name=value`
-- parser below) — a name with a dot or dash is left verbatim rather than
-- substituted; this restriction isn't surfaced anywhere user-visible.
local function substitute(s)
    return (s:gsub("{{%s*([%w_]+)%s*}}", function(name)
        return env_vars[name] or ("{{" .. name .. "}}")
    end))
end

-- Fold `params_rows` onto a (already variable-substituted) URL as a query
-- string.
local function url_with_params(base_url)
    local parts = {}
    for _, row in ipairs(params_rows) do
        if row.key ~= "" then
            parts[#parts + 1] = substitute(row.key) .. "=" .. substitute(row.value)
        end
    end
    if #parts == 0 then
        return base_url
    end
    local sep = base_url:find("?", 1, true) and "&" or "?"
    return base_url .. sep .. table.concat(parts, "&")
end

local function headers_map()
    local map = {}
    for _, row in ipairs(headers_rows) do
        if row.key ~= "" then
            map[substitute(row.key)] = substitute(row.value)
        end
    end
    return map
end

local function pretty_json(body)
    local ok, decoded = pcall(vimcode.json.decode, body or "")
    if ok then
        local ok2, encoded = pcall(vimcode.json.encode, decoded, { pretty = true })
        if ok2 then
            return encoded
        end
    end
    -- Not valid JSON (XML, plain text, empty body, ...): the MVP only
    -- pretty-prints JSON, so show the raw body unmodified rather than
    -- guessing at another format.
    return body or ""
end

-- Renders the combined Response-viewer text: status/timing/size, the
-- response headers list, and the pretty-printed body — folded into one
-- `text_display` rather than a sibling view, same MVP scope as before.
local function response_view_text()
    local names = {}
    for name in pairs(response_headers) do
        names[#names + 1] = name
    end
    table.sort(names)
    local header_lines = {}
    for _, name in ipairs(names) do
        header_lines[#header_lines + 1] = "  " .. name .. ": " .. tostring(response_headers[name])
    end
    local headers_block = #header_lines > 0 and table.concat(header_lines, "\n") or "  (none)"

    if response_pretty == "" and #names == 0 then
        return "(no response yet)"
    end

    return "Status: " .. status_text .. "\n\nHeaders:\n" .. headers_block .. "\n\nBody:\n" .. response_pretty
end

-- One `StyledText` span wrapping plain `text` — the shape every string-ish
-- `quadraui` field (a form label, a list item's text, ...) needs.
local function styled(text)
    return { spans = { { text = text } } }
end

local function styled_list(strings)
    local out = {}
    for i, s in ipairs(strings) do
        out[i] = styled(s)
    end
    return out
end

-- One `FormField`: `kind` is either a bare string (a unit `FieldKind`,
-- e.g. `"Label"`) or a single-key table naming a struct/tuple `FieldKind`
-- (e.g. `{ TextInput = { value = ... } }`).
local function field(id, label, kind)
    return { id = id, label = styled(label), kind = kind }
end

-- A single action button. `quadraui`'s standalone `FieldKind::Button` has
-- no keyboard activation at all — only the item-bearing kinds
-- (`ButtonRow`/`ToggleGroup`/`Toolbar`) get Enter/Space, because their
-- own item-focus cursor is what `Enter`/Space resolve against. A
-- one-item `ButtonRow` is therefore the only way a request-builder whose
-- harness drives it by keyboard (no click routing reaches a
-- `vimcode.ui.open` widget yet) can ever activate a button: same
-- `FormEvent::ButtonClicked { id }`, same single Tab stop, Enter/Space
-- now actually fires it.
local function button_field(id, label)
    return {
        id = id,
        label = styled(""),
        kind = { ButtonRow = { buttons = { { id = id, label = label } } } },
    }
end

-- An *empty* Lua table has no way to tell `ui.widget`'s Lua-to-JSON bridge
-- "I'm an empty array, not an empty object" — a table's shape is read off
-- its own content (a sequential-integer key makes it unambiguously a
-- `[...]`), and there is no content to read off an empty one. A `rows`/
-- `items` value of `{}` therefore lands on the wire as `{}` and fails the
-- widget's own "must be an array" schema check. A single placeholder row,
-- rather than an empty table, keeps the value genuinely non-empty — and
-- doubles as the empty-state hint a real "no headers yet" table wants
-- anyway.
local function key_value_rows(rows)
    if #rows == 0 then
        return { { cells = { styled(""), styled("") } } }
    end
    local out = {}
    for i, row in ipairs(rows) do
        out[i] = { cells = { styled(row.key), styled(row.value) } }
    end
    return out
end

-- ── Send ─────────────────────────────────────────────────────────────────

local function do_send()
    local url = url_with_params(substitute(current.url))
    local has_body = current.method == "POST" or current.method == "PUT" or current.method == "PATCH"
    status_text = "sending..."
    render_request()
    vimcode.http.request({
        method = current.method,
        url = url,
        headers = headers_map(),
        body = has_body and current.body or nil,
    }, function(resp)
        if resp.error then
            status_text = "ERROR: " .. tostring(resp.error)
            response_pretty = ""
            response_headers = {}
        else
            local size = #(resp.body or "")
            status_text = string.format("%d · %dms · %dB", resp.status, resp.elapsed_ms or 0, size)
            response_pretty = pretty_json(resp.body)
            response_headers = resp.headers or {}
            table.insert(history, 1, {
                method = current.method,
                url = url,
                status = resp.status,
                elapsed_ms = resp.elapsed_ms or 0,
                size = size,
            })
            -- Keep the persisted history bounded.
            while #history > 50 do
                table.remove(history)
            end
            persist("history", history)
        end
        render_request()
        render_response()
        render_history()
    end)
end

-- ── Request view (the hub) ──────────────────────────────────────────────
--
-- Field order (0-based, matching `src/harness/rest_client.rs`'s Tab-count
-- comments): 0 hdr(label) 1 url 2 method 3 body 4 header_key 5 header_value
-- 6 add_header 7 param_key 8 param_value 9 add_param 10 send 11 save
-- 12 status(read_only) 13 open_headers 14 open_params 15 open_response
-- 16 open_history 17 open_collections 18 open_env. Tab/Shift-Tab skip the
-- two non-interactive rows (0, 12); `url` is the first focusable row, so a
-- freshly opened tab starts there.

local function request_fields()
    return {
        field("hdr", "REST Client", "Label"),
        field("url", "URL", {
            TextInput = { value = current.url, placeholder = "https://host/path or {{base}}/path" },
        }),
        field("method", "Method", {
            Dropdown = { options = styled_list(method_options), selected_idx = method_index(current.method) },
        }),
        field("body", "Body", { TextArea = { value = current.body, visible_rows = 4 } }),
        field("header_key", "Header Key", { TextInput = { value = draft.header_key, placeholder = "X-Example" } }),
        field("header_value", "Header Value", { TextInput = { value = draft.header_value } }),
        button_field("add_header", "Add Header"),
        field("param_key", "Param Key", { TextInput = { value = draft.param_key, placeholder = "name" } }),
        field("param_value", "Param Value", { TextInput = { value = draft.param_value } }),
        button_field("add_param", "Add Param"),
        button_field("send", "Send"),
        button_field("save", "Save"),
        field("status", "Status", { ReadOnly = { value = styled(status_text) } }),
        button_field("open_headers", "Headers"),
        button_field("open_params", "Params"),
        button_field("open_response", "Response"),
        button_field("open_history", "History"),
        button_field("open_collections", "Collections"),
        button_field("open_env", "Environment"),
    }
end

local function handle_request_event(payload)
    local event = payload[2]
    if event == nil then
        return
    end
    if event.TextInputChanged ~= nil then
        local changed = event.TextInputChanged
        if changed.id == "url" then
            current.url = changed.value
        elseif changed.id == "body" then
            current.body = changed.value
        elseif changed.id == "header_key" then
            draft.header_key = changed.value
        elseif changed.id == "header_value" then
            draft.header_value = changed.value
        elseif changed.id == "param_key" then
            draft.param_key = changed.value
        elseif changed.id == "param_value" then
            draft.param_value = changed.value
        else
            return
        end
        render_request()
    elseif event.DropdownChanged ~= nil and event.DropdownChanged.id == "method" then
        current.method = method_options[event.DropdownChanged.selected_idx + 1]
        render_request()
    elseif event.ButtonClicked ~= nil then
        local id = event.ButtonClicked.id
        if id == "add_header" then
            if draft.header_key ~= "" then
                table.insert(headers_rows, { key = draft.header_key, value = draft.header_value })
                draft.header_key = ""
                draft.header_value = ""
                render_headers()
            end
            render_request()
        elseif id == "add_param" then
            if draft.param_key ~= "" then
                table.insert(params_rows, { key = draft.param_key, value = draft.param_value })
                draft.param_key = ""
                draft.param_value = ""
                render_params()
            end
            render_request()
        elseif id == "send" then
            do_send()
        elseif id == "save" then
            table.insert(collections, { method = current.method, url = current.url, body = current.body })
            persist("collections", collections)
            render_collections()
        elseif id == "open_headers" then
            render_headers()
            vimcode.ui.open(HEADERS_ID, { placement = "tab" })
        elseif id == "open_params" then
            render_params()
            vimcode.ui.open(PARAMS_ID, { placement = "tab" })
        elseif id == "open_response" then
            -- Reuses the bottom-panel dock slot instead of opening a new
            -- editor-area tab — a request's response is exactly the kind of
            -- disposable, below-the-editor result a dock (not a tab) suits.
            render_response()
            vimcode.ui.open(RESPONSE_ID, { placement = "panel" })
        elseif id == "open_history" then
            render_history()
            vimcode.ui.open(HISTORY_ID, { placement = "tab" })
        elseif id == "open_collections" then
            render_collections()
            vimcode.ui.open(COLLECTIONS_ID, { placement = "tab" })
        elseif id == "open_env" then
            render_env()
            vimcode.ui.open(ENV_ID, { placement = "tab" })
        end
    end
end

render_request = function()
    local w = ui.widget("form", { id = REQUEST_ID, fields = request_fields() })
    w:on("Form", handle_request_event)
    return w
end

-- ── Headers / Params (read-only, written from the Request hub above) ────

render_headers = function()
    return ui.widget("data_table", {
        id = HEADERS_ID,
        columns = { { title = "Key" }, { title = "Value" } },
        rows = key_value_rows(headers_rows),
    })
end

render_params = function()
    return ui.widget("data_table", {
        id = PARAMS_ID,
        columns = { { title = "Key" }, { title = "Value" } },
        rows = key_value_rows(params_rows),
    })
end

-- ── Response viewer ──────────────────────────────────────────────────────

local function response_lines()
    local lines = {}
    for line in (response_view_text() .. "\n"):gmatch("(.-)\n") do
        lines[#lines + 1] = { spans = { { text = line } } }
    end
    if #lines == 0 then
        lines[1] = { spans = { { text = "" } } }
    end
    return lines
end

render_response = function()
    return ui.widget("text_display", { id = RESPONSE_ID, lines = response_lines() })
end

-- ── History ──────────────────────────────────────────────────────────────

local function handle_history_event(payload)
    local event = payload[2]
    if event == nil or event.ItemActivated == nil then
        return
    end
    local h = history[event.ItemActivated.idx + 1]
    if h ~= nil then
        current.method = h.method
        current.url = h.url
        render_request()
    end
end

render_history = function()
    local items = {}
    for i, h in ipairs(history) do
        items[i] = {
            text = styled(h.method .. " " .. h.url),
            detail = styled(tostring(h.status) .. " " .. tostring(h.elapsed_ms) .. "ms"),
        }
    end
    -- See `key_value_rows`'s own doc for why `items` can never be the
    -- literal empty table `{}`.
    if #items == 0 then
        items[1] = { text = styled("(no requests sent yet)") }
    end
    local w = ui.widget("list", { id = HISTORY_ID, items = items, selected_idx = 0 })
    w:on("List", handle_history_event)
    return w
end

-- ── Collections ──────────────────────────────────────────────────────────
--
-- `quadraui::TreeView` wants its rows pre-flattened, so this builds one
-- fixed root ("Saved Requests", always expanded) plus one leaf row per
-- saved request, rather than the nested-children shape the old declarative
-- `Tree` body accepted.

local function handle_collections_event(payload)
    local event = payload[2]
    if event == nil or event.RowActivated == nil then
        return
    end
    local path = event.RowActivated.path
    if #path ~= 2 then
        return
    end
    local c = collections[path[2] + 1]
    if c ~= nil then
        current.method = c.method
        current.url = c.url
        current.body = c.body or ""
        render_request()
    end
end

render_collections = function()
    local rows = {
        { path = { 0 }, indent = 0, text = styled("Saved Requests"), is_expanded = true },
    }
    for i, c in ipairs(collections) do
        rows[#rows + 1] = {
            path = { 0, i - 1 },
            indent = 1,
            text = styled(c.method .. " " .. c.url),
        }
    end
    local w = ui.widget("tree", {
        id = COLLECTIONS_ID,
        rows = rows,
        selection_mode = "Single",
        style = { indent = 2, show_chevrons = true, chevron_expanded = "▾", chevron_collapsed = "▸" },
    })
    w:on("Tree", handle_collections_event)
    return w
end

-- ── Environment ──────────────────────────────────────────────────────────

local function env_vars_text(vars)
    local names = {}
    for name in pairs(vars) do
        names[#names + 1] = name
    end
    table.sort(names)
    local lines = {}
    for _, name in ipairs(names) do
        lines[#lines + 1] = name .. "=" .. vars[name]
    end
    return table.concat(lines, "\n")
end

-- The `vars` field's own literal text, exactly as typed — seeded from the
-- persisted `env_vars` once at load, then kept in lock-step with every
-- keystroke below. Re-rendering the field's `value` from this buffer
-- (rather than re-deriving it from the *parsed* `env_vars` on every
-- keystroke) matters: a line with no `=` yet (or a blank name before
-- one) parses to nothing, so deriving `value` from the parse result
-- would reset the field to "" on every keystroke before a line is
-- complete, making it impossible to ever type a variable at all.
local env_vars_buffer = env_vars_text(env_vars)

-- Reacts to `TextInputChanged` (fired per keystroke) rather than
-- `TextInputCommitted`, exactly like the Request view's `url`/`body`
-- fields — a `TextArea`'s Enter key inserts a newline rather than
-- committing, so waiting for `TextInputCommitted` alone would mean
-- `{{name}}` variables never take effect without an explicit blur/
-- Ctrl+Enter. Reparsing the whole buffer on every keystroke is cheap
-- enough for a handful of `name=value` lines.
local function handle_env_event(payload)
    local event = payload[2]
    if event == nil or event.TextInputChanged == nil or event.TextInputChanged.id ~= "vars" then
        return
    end
    env_vars_buffer = event.TextInputChanged.value
    local next_vars = {}
    for line in env_vars_buffer:gmatch("[^\n]+") do
        local name, value = line:match("^%s*([%w_]+)%s*=%s*(.-)%s*$")
        if name then
            next_vars[name] = value
        end
    end
    env_vars = next_vars
    persist("env_vars", env_vars)
    render_env()
end

render_env = function()
    local w = ui.widget("form", {
        id = ENV_ID,
        fields = {
            field("hdr", "Environment Variables", "Label"),
            field("vars", "name=value (one per line)", { TextArea = { value = env_vars_buffer, visible_rows = 6 } }),
        },
    })
    w:on("Form", handle_env_event)
    return w
end

-- ── Commands ─────────────────────────────────────────────────────────────

vimcode.command("RestClient", function()
    render_request()
    vimcode.ui.open(REQUEST_ID, { placement = "tab" })
end)
vimcode.command("RestClientHeaders", function()
    render_headers()
    vimcode.ui.open(HEADERS_ID, { placement = "tab" })
end)
vimcode.command("RestClientParams", function()
    render_params()
    vimcode.ui.open(PARAMS_ID, { placement = "tab" })
end)
vimcode.command("RestClientResponse", function()
    render_response()
    vimcode.ui.open(RESPONSE_ID, { placement = "tab" })
end)
vimcode.command("RestClientHistory", function()
    render_history()
    vimcode.ui.open(HISTORY_ID, { placement = "tab" })
end)
vimcode.command("RestClientCollections", function()
    render_collections()
    vimcode.ui.open(COLLECTIONS_ID, { placement = "tab" })
end)
vimcode.command("RestClientEnv", function()
    render_env()
    vimcode.ui.open(ENV_ID, { placement = "tab" })
end)
