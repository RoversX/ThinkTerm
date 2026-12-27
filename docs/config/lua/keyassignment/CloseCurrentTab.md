# `CloseCurrentTab`

Closes the current tab, terminating all contained panes.  If that was the last
tab, closes that window.  If that was the last window, wezterm terminates.

```lua
config.keys = {
  {
    key = 'w',
    mods = 'CMD',
    action = wezterm.action.CloseCurrentTab { confirm = true },
  },
}
```

With `confirm = true`, ThinkTerm asks once if any pane in the tab requires
confirmation, including hidden pane tabs. This includes terminals managed
by a local or remote session server. For directly run terminals, see
[skip_close_confirmation_for_processes_named](../config/skip_close_confirmation_for_processes_named.md).

With `confirm = false`, ThinkTerm immediately closes the tab and terminates
its panes without prompting.

