-- Agent Board: open the live status board in the Rex client's browser.
--
-- Installed by `rex-board install`. The binary path and port are filled in at
-- install time so the action works without `rex-board` being on PATH.

local BIN = "__BIN__"
local PORT = __PORT__

local function trim(s)
  return (s or ""):gsub("^%s+", ""):gsub("%s+$", "")
end

-- Start the board server if it is not already up, and return its URL.
local function ensure_server()
  local r, err = rex.exec({ BIN, "ensure", "--port", tostring(PORT) }, { timeout = 30 })
  if r == nil then
    error("could not run " .. BIN .. ": " .. tostring(err), 0)
  end
  if not r.ok then
    error("rex-board ensure failed: " .. trim(r.stderr ~= "" and r.stderr or r.stdout), 0)
  end
  local url = trim(r.stdout)
  if url == "" then
    error("rex-board ensure printed no URL", 0)
  end
  return url
end

-- Ask the Rex app that ran the action to open the URL. Without an attached app
-- the URL is returned instead, so `rex do board` still prints where to go.
local function open_in_client(ctx, url)
  local client_id = ctx and ctx.client_id or nil
  if client_id == nil or client_id == "" then
    local list = rex.call("client.list", {})
    for _, c in ipairs((list and list.clients) or {}) do
      if (c.info or {}).kind == "app" and c.connection_state ~= "lost" then
        client_id = c.client_id
        break
      end
    end
  end
  if client_id == nil or client_id == "" then
    return { url = url, opened = false, reason = "no Rex app connected" }
  end
  local r, err = rex.call("client.perform", {
    client_id = client_id,
    action = "client.url.open",
    args = { url = url },
    timeout_ms = 5000,
  })
  if r == nil then
    return { url = url, opened = false, reason = tostring(err) }
  end
  return { url = url, opened = true }
end

rex.action{
  name = "board",
  title = "Agent Board",
  description = "Open the live agent status board in the browser. Starts the board server if needed.",
  category = "Rex Board",
  keywords = "agent agents board status kanban claude codex pi",
  run = function(ctx)
    return open_in_client(ctx, ensure_server())
  end,
}

-- Open a new window (tab) in this session with the terminal panel running.
local function open_panel_tab(ctx, args)
  -- Start the server first so the panel has a state to draw right away.
  ensure_server()
  local w, err = rex.session.new_window{
    session_id = ctx and ctx.session_id or nil,
    window_label = "Agent Board",
    focus = true,
    layout = rex.layout.block{
      flavor = "com.superlogical.terminal.shell",
      label = "agent-board",
      options = {
        shell = "none",
        command = { BIN, "panel", "--port", tostring(PORT) },
        -- A Ctrl-C in the panel should not close the tab: the user may want
        -- to read the last frame or re-run it.
        exit = { on_completion = false },
      },
    },
  }
  if err ~= nil then error(err, 0) end
  return { window_id = w and w.window_id or nil, block_ids = w and w.block_ids or nil }
end

rex.action{
  name = "board_tab",
  title = "Agent Board: Open Panel Tab",
  description = "Open a new tab in this session with the live agent board in the terminal.",
  category = "Rex Board",
  keywords = "agent board panel tab terminal status kanban",
  run = function(ctx)
    return open_panel_tab(ctx)
  end,
}

rex.action{
  name = "board_url",
  title = "Agent Board: Copy URL",
  description = "Start the board server if needed and return its address.",
  category = "Rex Board",
  keywords = "agent board url address",
  run = function()
    return { url = ensure_server() }
  end,
}

-- Change (or read) how often the board rescans every host. Takes effect on the
-- running server, so the browser board and the panel both follow immediately.
rex.action{
  name = "board_refresh",
  title = "Agent Board: Set Refresh Interval",
  description = "Set how often the board rescans hosts, e.g. 5s, 500ms, 2m (empty: show the current value).",
  category = "Rex Board",
  keywords = "agent board refresh interval poll scan speed",
  args = { value = "string?" },
  run = function(ctx, args)
    ensure_server()
    local v = trim((args and args.value) or "")
    if v == "" then
      local r = rex.exec({ BIN, "refresh", "--port", tostring(PORT) }, { timeout = 15 })
      if r == nil then error("could not run " .. BIN, 0) end
      if not r.ok then error(trim(r.stderr ~= "" and r.stderr or r.stdout), 0) end
      return { refresh = trim(r.stdout) }
    end
    local r, err = rex.exec({ BIN, "refresh", "--port", tostring(PORT), v }, { timeout = 15 })
    if r == nil then error("could not run " .. BIN .. ": " .. tostring(err), 0) end
    if not r.ok then error(trim(r.stderr ~= "" and r.stderr or r.stdout), 0) end
    return { refresh = trim(r.stdout) }
  end,
}