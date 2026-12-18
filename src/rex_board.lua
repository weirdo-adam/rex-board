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

-- Put text on the clipboard of the machine running the action (the user's
-- Mac for a local action). Returns true when a clipboard tool ran.
local function copy_to_clipboard(text)
  local candidates = {
    { "pbcopy" },
    { "wl-copy" },
    { "xclip", "-selection", "clipboard" },
    { "xsel", "--clipboard", "--input" },
  }
  for _, cmd in ipairs(candidates) do
    local r = rex.exec(cmd, { stdin = text, timeout = 5 })
    if r ~= nil and r.ok then
      return true
    end
  end
  return false
end

-- Show a one-item picker so the result is visible in the command palette.
-- Returns immediately when there is no client (CLI runs, scripts).
local function show_result(title, text, subtitle, icon)
  if rex.ui == nil or rex.ui.pick == nil then
    return
  end
  rex.ui.pick{
    title = title,
    items = {
      { id = text, title = text, subtitle = subtitle, icon = icon or "link" },
    },
    timeout = 8,
  }
end

-- Ask for a refresh value in the command palette. Returns nil when cancelled
-- or when there is no client to ask.
local function ask_refresh(current)
  if rex.ui == nil or rex.ui.input == nil then
    return nil
  end
  local value = rex.ui.input{
    title = "Board scan interval",
    placeholder = "5s, 500ms, 2m",
    value = current or "",
    confirm = "Set interval",
    timeout = 60,
  }
  if value == nil then
    return nil
  end
  value = trim(value)
  if value == "" then
    return nil
  end
  return value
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
  local refresh = trim((args and args.value) or "")
  if refresh ~= "" then
    local r = rex.exec({ BIN, "ensure", "--port", tostring(PORT), "--refresh", refresh }, { timeout = 30 })
    if r == nil then error("could not run " .. BIN, 0) end
    if not r.ok then error(trim(r.stderr ~= "" and r.stderr or r.stdout), 0) end
  else
    ensure_server()
  end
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
  args = { value = "string?" },
  run = function(ctx, args)
    return open_panel_tab(ctx, args)
  end,
}

rex.action{
  name = "board_url",
  title = "Agent Board: Copy URL",
  description = "Start the board server if needed and copy its address to the clipboard.",
  category = "Rex Board",
  keywords = "agent board url address copy clipboard",
  run = function()
    local url = ensure_server()
    local copied = copy_to_clipboard(url)
    show_result(
      "Agent Board URL",
      url,
      copied and "copied to the clipboard" or "copy it from here",
      "link")
    return { url = url, copied = copied }
  end,
}

-- Change (or read) how often the board rescans every host. Takes effect on the
-- running server, so the browser board and the panel both follow immediately.
rex.action{
  name = "board_refresh",
  title = "Agent Board: Set Refresh Interval…",
  description = "Set how often the board rescans hosts, e.g. 5s, 500ms, 2m. Prompts for the value in the command palette.",
  category = "Rex Board",
  keywords = "agent board refresh interval poll scan speed",
  args = { value = "string?" },
  run = function(ctx, args)
    ensure_server()

    -- Read the current interval so the prompt starts from it and so an empty
    -- argument means "show me" rather than "change to empty".
    local cur = rex.exec({ BIN, "refresh", "--port", tostring(PORT) }, { timeout = 15 })
    if cur == nil then error("could not run " .. BIN, 0) end
    if not cur.ok then error(trim(cur.stderr ~= "" and cur.stderr or cur.stdout), 0) end
    local current = trim(cur.stdout)

    local v = trim((args and args.value) or "")
    if v == "" then
      if ctx ~= nil and (ctx.origin == "palette" or ctx.origin == "key") then
        v = ask_refresh(current) or ""
      end
    end
    if v == "" then
      show_result("Board scan interval", current, "every " .. current .. " · cancel to keep", "clock")
      return { refresh = current }
    end

    local r, err = rex.exec({ BIN, "refresh", "--port", tostring(PORT), v }, { timeout = 15 })
    if r == nil then error("could not run " .. BIN .. ": " .. tostring(err), 0) end
    if not r.ok then error(trim(r.stderr ~= "" and r.stderr or r.stdout), 0) end
    local applied = trim(r.stdout)
    show_result("Board scan interval", applied, "every " .. applied, "clock")
    return { refresh = applied }
  end,
}

-- Jump to the session/pane an agent is running in. The board knows every
-- card's `session_id` and `block_id`, so this is a matter of asking the server
-- to focus that block. With no `value` (or "pick") the palette lists the cards
-- that can be focused, newest first.
rex.action{
  name = "board_focus",
  title = "Agent Board: Focus Agent…",
  description = "Jump to the Rex session and pane where an active agent is running.",
  category = "Rex Board",
  keywords = "agent board focus jump session pane switch window",
  args = { value = "string?" },
  run = function(ctx, args)
    local url = ensure_server()
    local out = rex.exec({ BIN, "cards", "--port", tostring(PORT) }, { timeout = 15 })
    if out == nil then error("could not run " .. BIN, 0) end
    if not out.ok then error(trim(out.stderr ~= "" and out.stderr or out.stdout), 0) end
    local cards
    if rex.json ~= nil and rex.json.decode ~= nil then
      local ok, decoded = pcall(rex.json.decode, out.stdout)
      cards = ok and decoded or nil
    end
    if type(cards) ~= "table" or #cards == 0 then
      show_result("Agent Board", "no active agents to focus", "open " .. url, "layout")
      return { focused = false, reason = "no cards" }
    end

    local want = trim((args and args.value) or "")
    local target = nil
    local picks = {}

    local function label(c)
      local name = (c.owner and c.owner.session_label) or c.session or c.title or c.app or "agent"
      local where = c.host or "local"
      local state = c.lane or c.state or "?" 
      return {
        id = (c.session_id or "") .. "|" .. (c.block_id or ""),
        title = tostring(name),
        subtitle = tostring(c.app or "") .. (c.msg and (" · " .. c.msg) or ""),
        detail = tostring(where) .. " · " .. tostring(state),
      }
    end

    for _, c in ipairs(cards) do
      if c.session_id and c.block_id and (want == "" or want == "pick") then
        picks[#picks + 1] = label(c)
      end
    end

    if want ~= "" and want ~= "pick" and want ~= "first" then
      for _, c in ipairs(cards) do
        local sid = tostring(c.session_id or "")
        local bid = tostring(c.block_id or "")
        if sid == want or bid == want or sid .. "|" .. bid == want then
          target = c
          break
        end
      end
      if target == nil then
        show_result("Agent Board", "no card matches " .. want, "try picking one from the list", "search")
        return { focused = false, reason = "no match" }
      end
    elseif (want == "" or want == "pick") then
      if #picks == 0 then
        show_result("Agent Board", "no card reports a session to focus", url, "layout")
        return { focused = false, reason = "no session ids" }
      end
      if rex.ui == nil or rex.ui.pick == nil then
        return { cards = picks }
      end
      local chosen = rex.ui.pick{
        title = "Focus agent pane",
        items = picks,
        timeout = 60,
      }
      if chosen == nil then
        return { focused = false, reason = "cancelled" }
      end
      for _, c in ipairs(cards) do
        if tostring(c.session_id or "") .. "|" .. tostring(c.block_id or "") == chosen then
          target = c
          break
        end
      end
    else
      target = cards[1]
    end

    if target == nil then
      return { focused = false, reason = "no target" }
    end

    -- Focusing goes through the CLI: a card collected from another host lives
    -- in that host's Rex server, and a config-loaded action has no handle on it
    -- (`rex.server(label)` says "the request being handled did not list one"),
    -- so `rex-board focus` re-runs `rex -S <host> do` for us. The session also
    -- has to be attached to that control stream first, or the call fails with
    -- `409 stream is not attached to session`.
    local host = trim(target.host or "local")
    local r = rex.exec({
      BIN,
      "focus",
      "--host",
      host,
      "--session",
      tostring(target.session_id),
      "--block",
      tostring(target.block_id),
    }, { timeout = 20 })
    if r == nil then
      show_result("Agent Board", "could not run " .. BIN, "try again", "alert")
      return { focused = false, reason = "cannot run rex-board" }
    end
    if not r.ok then
      local why = trim(r.stderr ~= "" and r.stderr or r.stdout)
      show_result(
        "Agent Board",
        "could not focus " .. tostring(target.block_id) .. " on " .. host,
        why,
        "alert")
      return { focused = false, reason = why }
    end
    -- `focus` prints the window it found and how many desktop clients it
    -- switched; pass them through so a script run of the action can tell.
    local shown, window_id = 0, nil
    if r.stdout ~= nil and r.stdout ~= "" then
      local ok, v = pcall(rex.json.decode, r.stdout)
      if ok and type(v) == "table" then
        shown = tonumber(v.shown_in) or 0
        window_id = v.window_id
      end
    end
    return {
      focused = true,
      host = host,
      session_id = target.session_id,
      block_id = target.block_id,
      window_id = window_id,
      shown_in = shown,
      app = target.app,
    }
  end,
}
