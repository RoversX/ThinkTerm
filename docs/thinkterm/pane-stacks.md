# Pane stack shortcuts and search

These shortcuts apply to the native desktop client:

| Shortcut | Action |
| --- | --- |
| Ctrl+Alt+PageUp | Previous pane in the focused stack |
| Ctrl+Alt+PageDown | Next pane in the focused stack |
| Unbound | New Pane Tab |

Choose **New Pane Tab** from the command palette or bind a shortcut in
Settings > Keymap. Like the pane's `+` button, the command opens a terminal
in the focused pane and selects it. The new terminal uses the pane's domain
and working directory. When the pane is zoomed, the new tab stays zoomed.

To move the `+` button, open
Settings > Appearance > Window and sidebar > New pane tab button
and choose **Right edge** (the default) or **After last tab**.

For a background job in the same local pane, use
[`thinkterm cli spawn --stack`](../cli/cli/spawn.md#background-pane-tabs).

Cycling follows the second-level tab bar's order and wraps at either end.
It stays within the focused stack when the tab also contains splits, preserves
zoom, and does nothing for a stack with one pane. Ctrl+PageUp/PageDown still
switches top-level tabs; Ctrl+Shift+PageUp/PageDown still reorders them.

The command palette and Settings > Keymap list "Activate previous pane in
stack", "Activate next pane in stack", and "Search panes across tabs".
Searching has no default shortcut, so that Ctrl+Alt+P still reaches programs
in the terminal (Emacs' C-M-p); open it from the command palette, or give it a
key as below.

## Configure in thinkterm.lua

The Lua module keeps the name `wezterm` for compatibility. Add the bindings
to `config.keys` after any keys your file already sets: this appends to them,
where `config.keys = { ... }` would replace them all.

```lua
local wezterm = require 'wezterm'
local act = wezterm.action
local config = wezterm.config_builder()

config.keys = config.keys or {}
for _, binding in ipairs {
  { key = 'PageUp', mods = 'CTRL|ALT', action = act.ActivatePaneInStackRelative(-1) },
  { key = 'PageDown', mods = 'CTRL|ALT', action = act.ActivatePaneInStackRelative(1) },
  -- Optional. This takes Ctrl+T away from the shell and terminal programs.
  { key = 't', mods = 'CTRL', action = act.SpawnPaneInStack },
  -- Searching has no default; this gives it one.
  { key = 'p', mods = 'CTRL|ALT', action = act.ShowPaneNavigator },
} do
  table.insert(config.keys, binding)
end

return config
```

Change `key` and `mods` to add your preferred shortcuts. To remove an original
default shortcut, bind it to `act.DisableDefaultAssignment`. Settings > Keymap
overrides file bindings for the same key combination.

`ActivatePaneInStackRelative(offset)` accepts any signed offset. Zero and
offsets that return to the current pane have no effect.

## Search pane names across tabs

`ShowPaneNavigator` opens a fuzzy search of every pane in the current window.
It includes hidden stack entries, panes outside the zoomed split, and custom
names set by renaming a pane tab. Each result includes its top-level tab name
and position to help distinguish matching names. Type to filter, use the arrow
keys to choose a result, and press Enter to focus it. Escape cancels.

Selecting a result switches to its tab and activates that pane in its stack.
A collapsed stack is restored. Zoom is preserved within the zoomed stack;
selecting a pane in another split exits zoom so the pane can be shown.
Search includes connected remote panes in this window. Other windows and
saved, disconnected sessions are outside its scope. Results are captured when
the picker opens; reopen it to refresh the list after panes are added or renamed.

For a customized picker, use:

```lua
act.ShowLauncherArgs {
  flags = 'FUZZY|PANES',
  title = 'Find a pane',
}
```

The `PANES` flag can be combined with existing launcher flags such as `TABS`.
`ActivatePaneById(id)` focuses a specific pane in the current window and is
the action the picker uses. Pane IDs belong to the running mux session and may
change after a restart.
