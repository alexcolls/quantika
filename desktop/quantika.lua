-- The Quantika window's WezTerm config: your wezterm-config, with quantika-cli's keys passed
-- through, and its project tabs. Adapted from Kalipso's kalipso.lua.
local wezterm = require 'wezterm'
local act = wezterm.action

-- The base config: bundled next to this file, else Kalipso's copy of wezterm-config, else
-- your own WezTerm config. Not require: its search path ignores --config-file.
local home = wezterm.home_dir
local bases = {
  wezterm.config_dir .. '/base.lua',
  home .. '/.local/lib/kalipso/config/base.lua',
  home .. '/.config/wezterm/wezterm.lua',
}
local config, base_dir
for _, path in ipairs(bases) do
  local file = io.open(path, 'r')
  if file then
    file:close()
    config = dofile(path)
    base_dir = path:match '^(.*)/[^/]*$'
    break
  end
end
config = config or wezterm.config_builder()
config.keys = config.keys or {}

config.font_dirs = { base_dir and (base_dir .. '/fonts') or 'fonts' }
config.check_for_updates = false
config.default_prog = nil -- The login shell.
-- quantika-cli's footer is its last row: no padding under it.
if config.window_padding then
  config.window_padding.bottom = 0
end
-- Lets quantika-cli tell Shift+Enter from Enter, for new lines in Claude. Only programs that ask get it.
config.enable_kitty_keyboard = true

-- quantika-cli asks the window for things through user variables:
--   QUANTIKA_OPACITY  the window's opacity in percent, from the Layout popover.
--   QUANTIKA_THEME    the theme quantika-cli wears, for the window's other panes, its splits, to
--                     wear it too: the number of one of base.lua's, 0 for none, or else its
--                     colors, background, foreground and cursor, then a gradient's from the top.
--   QUANTIKA_DO       `split Up|Down|Left|Right`, `tab`, `window`, `next` or `previous`, then a
--                     count, so asking the same again is still a change.
--   QUANTIKA_EDGE     `first` or `last` when Alt+← or Alt+→ would walk out of its tabs.
-- Opacity and theme are also read on each status update: one set as the window opens comes
-- before it listens.
local themes = {} -- The theme each window was given last, to give it only once.

local shared = config.colors or {} -- base.lua's first theme, whose ANSI colors every theme has.
-- `part` of color `b` mixed into color `a`, both as #RRGGBB.
local function mix(a, b, part)
  local out = '#'
  for i = 2, 6, 2 do
    local x, y = tonumber(a:sub(i, i + 1), 16), tonumber(b:sub(i, i + 1), 16)
    out = out .. string.format('%02X', math.floor(x + (y - x) * part + 0.5))
  end
  return out
end
-- A theme base.lua hasn't got, from QUANTIKA_THEME's colors, as base.lua makes its own, and its
-- gradient if it has one. Nil for a number.
local function theme_of(spec)
  local c = {}
  for hex in spec:gmatch '#%x%x%x%x%x%x' do
    c[#c + 1] = hex
  end
  if #c < 3 then
    return nil
  end
  local background, foreground, cursor = c[1], c[2], c[3]
  local selection = mix(background, cursor, 0.3)
  local gradient = #c > 3 and { orientation = 'Vertical', colors = { table.unpack(c, 4) } } or nil
  return {
    background = background,
    foreground = foreground,
    cursor_bg = cursor,
    cursor_fg = background,
    cursor_border = cursor,
    selection_bg = selection,
    selection_fg = '#FFFFFF',
    split = cursor,
    ansi = shared.ansi,
    brights = shared.brights,
    tab_bar = {
      background = background,
      active_tab = { bg_color = selection, fg_color = foreground, intensity = 'Bold' },
      inactive_tab = { bg_color = background, fg_color = '#888888' },
      inactive_tab_hover = { bg_color = selection, fg_color = foreground },
      new_tab = { bg_color = background, fg_color = foreground },
    },
  }, gradient
end

-- base.lua's themes have no gradient: one picked, from quantika-cli or Alt+1…0, takes it away.
for i = 1, 10 do
  wezterm.on('trigger-theme-' .. i, function(window)
    local overrides = window:get_config_overrides() or {}
    if overrides.window_background_gradient then
      overrides.window_background_gradient = nil
      window:set_config_overrides(overrides)
    end
  end)
end
local function follow(window, pane)
  local vars = pane:get_user_vars()
  local overrides = window:get_config_overrides() or {}
  local percent = tonumber(vars.QUANTIKA_OPACITY)
  if percent and overrides.window_background_opacity ~= percent / 100 then
    overrides.window_background_opacity = percent / 100
    window:set_config_overrides(overrides)
  end
  local theme, id = vars.QUANTIKA_THEME, window:window_id()
  if theme and themes[id] ~= theme then
    themes[id] = theme
    local colors, gradient = theme_of(theme)
    if colors or theme == '0' then
      overrides.colors = colors
      overrides.window_background_gradient = gradient
      window:set_config_overrides(overrides)
    else
      wezterm.emit('trigger-theme-' .. theme, window, pane) -- base.lua's Alt+1…0.
    end
  end
end

-- A new quantika-cli on its welcome, to pick the project it opens: a project of its own, with
-- its own session.
local welcome = {
  args = { 'sh', '-c', 'PATH="$HOME/.local/bin:$PATH" exec "${QUANTIKA_CLI:-quantika-cli}"' },
  cwd = home,
  set_environment_variables = { QUANTIKA_WELCOME = '1' },
}

wezterm.on('update-status', follow)
wezterm.on('user-var-changed', function(window, pane, name, value)
  follow(window, pane)
  if name ~= 'QUANTIKA_DO' then
    return
  end
  local what, side = value:match '^(%a+) ?(%a*)'
  if what == 'split' then
    window:perform_action(act.SplitPane { direction = side, size = { Percent = 50 } }, pane)
  elseif what == 'tab' then
    window:perform_action(act.SpawnCommandInNewTab(welcome), pane)
  elseif what == 'window' then
    window:perform_action(act.SpawnCommandInNewWindow(welcome), pane)
  elseif what == 'next' or what == 'previous' then
    window:perform_action(act.ActivateTabRelative(what == 'next' and 1 or -1), pane)
  end
end)

-- quantika-cli sets the QUANTIKA user variable while it runs, on the alternate screen. Then
-- Alt+1-9 go to it, for its panes' tabs; otherwise they do what the base config says (themes).
local function is_quantika(pane)
  return pane:get_user_vars().QUANTIKA == '1' and pane:is_alt_screen_active()
end
local function quantika_or(key, mods, fallback)
  return wezterm.action_callback(function(window, pane)
    if is_quantika(pane) then
      window:perform_action(act.SendKey { key = key, mods = mods }, pane)
    elseif fallback then
      window:perform_action(fallback, pane)
    end
  end)
end

-- Alt+arrows walk quantika-cli's tabs and on into the panes beside it, as if theirs were more
-- tabs: across with ← and →, and up and down with ↑ and ↓, which quantika-cli has no use for.
local function walk(side)
  return wezterm.action_callback(function(window, pane)
    local tab = pane:tab()
    local beside = tab and tab:get_pane_direction(side)
    if is_quantika(pane) then
      local edge = side == 'Left' and 'first' or 'last'
      if not (beside and pane:get_user_vars().QUANTIKA_EDGE == edge) then
        -- Its next tab, or round to its first.
        return window:perform_action(act.SendKey { key = side .. 'Arrow', mods = 'ALT' }, pane)
      end
    end
    if beside then
      beside:activate()
      if is_quantika(beside) then
        -- In at the end nearest: its first tab from the left, its last from the right.
        local key = side == 'Right' and 'Home' or 'End'
        window:perform_action(act.SendKey { key = key, mods = 'ALT' }, beside)
      end
    end
  end)
end
local walked = {}
for _, binding in ipairs(config.keys) do
  local side = binding.mods == 'ALT' and binding.key:match '^(%a+)Arrow$'
  if side == 'Left' or side == 'Right' then
    binding.action = walk(side)
    walked[side] = true
  elseif side then
    binding.action = act.ActivatePaneDirection(side)
  elseif binding.mods == 'ALT' and binding.key:match '^%d$' and binding.key ~= '0' then
    binding.action = quantika_or(binding.key, 'ALT', binding.action)
  end
end
-- A base config without them, such as your own, still walks.
for _, side in ipairs { 'Left', 'Right' } do
  if not walked[side] then
    table.insert(config.keys, { key = side .. 'Arrow', mods = 'ALT', action = walk(side) })
  end
end

-- A tab with quantika-cli in it is named after its project, which quantika-cli makes its
-- title, even while a split beside it has the focus.
wezterm.on('format-tab-title', function(tab, _, _, _, _, max_width)
  for _, pane in ipairs(tab.panes) do
    if pane.user_vars.QUANTIKA == '1' then
      local title = string.format(' %d: %s ', tab.tab_index + 1, pane.title)
      return wezterm.truncate_right(title, max_width)
    end
  end
end)

-- A new Quantika on its welcome in a new tab, not a shell, by key or the tab bar's +.
-- Ctrl+Tab and Ctrl+PgUp/PgDn switch between them.
table.insert(config.keys, { key = 't', mods = 'CTRL|SHIFT', action = act.SpawnCommandInNewTab(welcome) })
-- Ctrl+Shift+C copies WezTerm's own selection, a Shift+drag over quantika-cli or any drag in a
-- shell. With none it leaves the clipboard alone: WezTerm would copy an empty one over what
-- quantika-cli copied when its drag ended.
table.insert(config.keys, {
  key = 'c',
  mods = 'CTRL|SHIFT',
  action = wezterm.action_callback(function(window, pane)
    if window:get_selection_text_for_pane(pane) ~= '' then
      window:perform_action(act.CopyTo 'Clipboard', pane)
    end
  end),
})
wezterm.on('new-tab-button-click', function(window, pane, button)
  if button == 'Left' then
    window:perform_action(act.SpawnCommandInNewTab(welcome), pane)
    return false
  end
end)

if wezterm.target_triple:find 'linux' then
  -- AltGr+←/→ switch project tabs too. WezTerm hides AltGr from bindings and programs, so
  -- AltGr+← comes as a plain ←, but its press can be bound: it readies ← and → for one switch,
  -- for a moment. Any other key goes on as usual, as AltGr+2's @ does.
  -- ponytail: WezTerm never reports AltGr's release, so AltGr tapped alone and then ← within the
  -- timeout switches too.
  table.insert(config.keys, {
    key = 'phys:RightAlt',
    action = act.ActivateKeyTable {
      name = 'altgr',
      one_shot = true,
      until_unknown = true,
      replace_current = true, -- AltGr pressed twice readies one switch, not two.
      timeout_milliseconds = 1500,
    },
  })
  config.key_tables = config.key_tables or {}
  config.key_tables.altgr = {
    { key = 'LeftArrow', action = act.ActivateTabRelative(-1) },
    { key = 'RightArrow', action = act.ActivateTabRelative(1) },
  }
end

return config
