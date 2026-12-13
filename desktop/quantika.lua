-- The Quantika window's WezTerm config: your wezterm-config, with quantika-cli's keys passed
-- through. Adapted from Kalipso's kalipso.lua.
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

-- quantika-cli sets the QUANTIKA user variable while it runs, on the alternate screen. Then
-- Alt+1-4 and Alt+arrows go to it; otherwise they do what the base config says (themes, panes).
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
local passed = { ['1'] = true, ['2'] = true, ['3'] = true, ['4'] = true,
  LeftArrow = true, RightArrow = true, UpArrow = true, DownArrow = true }
for _, binding in ipairs(config.keys) do
  if binding.mods == 'ALT' and passed[binding.key] then
    binding.action = quantika_or(binding.key, 'ALT', binding.action)
  end
end

-- A tab running quantika-cli is called Quantika, even while a split beside it has the focus.
wezterm.on('format-tab-title', function(tab, _, _, _, _, max_width)
  for _, pane in ipairs(tab.panes) do
    if pane.user_vars.QUANTIKA == '1' then
      return wezterm.truncate_right(string.format(' %d: Quantika ', tab.tab_index + 1), max_width)
    end
  end
end)

-- A new Quantika in a new tab, by key or the tab bar's +.
local app = { args = { 'sh', '-c', 'PATH="$HOME/.local/bin:$PATH" exec "${QUANTIKA_CLI:-quantika-cli}"' } }
table.insert(config.keys, { key = 't', mods = 'CTRL|SHIFT', action = act.SpawnCommandInNewTab(app) })
wezterm.on('new-tab-button-click', function(window, pane, button)
  if button == 'Left' then
    window:perform_action(act.SpawnCommandInNewTab(app), pane)
    return false
  end
end)

return config
