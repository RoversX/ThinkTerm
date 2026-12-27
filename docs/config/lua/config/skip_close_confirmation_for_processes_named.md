---
tags:
  - exit_behavior
---
# `skip_close_confirmation_for_processes_named`

{{since('20210404-112810-b63a949d')}}

For terminals the desktop app runs directly, ThinkTerm checks the process
tree when closing a pane, tab or window. If every process name is on this
list, it skips the confirmation. Shell builtins such as Bash's `read` run
inside the shell and have no separate process name.

For terminals managed by a local or remote session server, closing a pane
or tab ends its programs. The default close actions ask for confirmation
even when the shell appears idle. Closing a window that leaves its sessions
running needs no confirmation.

The default value for this setting is shown below:

```lua
config.skip_close_confirmation_for_processes_named = {
  'bash',
  'sh',
  'zsh',
  'fish',
  'tmux',
  'nu',
  'cmd.exe',
  'pwsh.exe',
  'powershell.exe',
}
```

More advanced control over this behavior can be achieved by defining a
[mux-is-process-stateful](../mux-events/mux-is-process-stateful.md) event handler.

