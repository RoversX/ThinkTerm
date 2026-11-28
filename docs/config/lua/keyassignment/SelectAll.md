# `SelectAll`

Selects all the text of the current pane: its scrollback and its screen.
Copying it (`CopyTo`) then copies the whole pane. It is bound to
`SUPER+a` (`⌘A` on macOS) and `CTRL+SHIFT+a`; where a field has the
keyboard (a rename, a search box), those select the field's text instead.

A selection made by `SelectAll` stays while the program redraws its rows
(a spinner, a status line), until something is typed into the pane. On a
pane whose rows come from a session server or a remote host, the copy
waits for the rows it does not hold yet, and goes to the clipboard once
all of them have come.

```lua
config.keys = {
  { key = 'a', mods = 'SUPER', action = wezterm.action.SelectAll },
}
```
