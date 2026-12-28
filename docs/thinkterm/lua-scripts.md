# Lua scripts that work with your panes

`thinkterm run FILE` runs a Lua script that can split panes, open tabs, type
in them, read what they show, and run a command and wait for its status:

```lua
local mux = require('wezterm').mux
local here = mux.current_pane()

local tests = here:split { direction = 'Right' }
local status = tests:run 'npm test'
print(status == 0 and 'passed' or 'failed')
```

The script has a process of its own and reaches the panes as `thinkterm cli`
does, so one that hangs holds up nothing else, and Ctrl+C stops it. ThinkTerm
never runs a script by itself. A script can do what you can do at a prompt:
read one that someone else wrote before you run it.

## What there is to call

`current_pane`, `run`, `wait` and `close` are a script's only. The others are
named as in the configuration file's `wezterm.mux`.

| Call | What it does |
| --- | --- |
| `mux.current_pane()` | The pane the script runs in, or the one with the focus if it was started outside ThinkTerm |
| `mux.get_pane(id)` | The pane `thinkterm cli list` shows with that id |
| `pane:split { ... }` | Splits the pane, and gives the new one |
| `pane:window():spawn_tab { ... }` | Opens a tab, and gives the tab, its pane and the window |
| `pane:send_text(text)` | Types `text`; `\r` in it is Enter, `\x03` is Ctrl+C |
| `pane:send_paste(text)` | Pastes `text` |
| `pane:get_lines_as_text(rows)` | The last `rows` rows, or those on the screen if no number is given |
| `pane:run(command, { timeout = ... })` | Types `command` at the shell's prompt and waits for it to end |
| `pane:wait { timeout = ... }` | Waits for the program the pane was opened with to end |
| `pane:close()` | Closes the pane |
| `pane:pane_id()`, `tab:tab_id()`, `window:window_id()` | The ids that `thinkterm cli` takes |

`split` takes a `direction` (`'Right'`, `'Left'`, `'Top'` or `'Bottom'`), a
`size` (below 1 a share of the pane, otherwise a number of cells) and
`top_level = true` to split the whole tab. Both it and `spawn_tab` take:

- `args`, the program to start instead of your shell: `{ 'npm', 'run', 'dev' }`.
- `cwd`, its folder. A relative one is looked for from where the script was
  started, and one that is not there is an error.
- `set_environment_variables`, such as `{ PORT = '3000' }`.

With any of these three options, a split of a local pane inherits the
script's environment. Remote splits and new tabs use the environment of
the machine that starts the program. A window's default destination for
new tabs can be remote even when the current pane is local.

ThinkTerm keeps the script's inherited environment on this machine. The
remote host receives the arguments, working directory and variables you
name in `set_environment_variables`.

A 0.7.3 host clears its environment before starting a program. To help it
find programs by name, ThinkTerm supplies a fixed search path of system
directories unless you set `PATH` yourself. For tools installed elsewhere,
use an absolute program path or specify the host's `PATH` in the script.
Newer hosts use their own search path unless you override it.

If an older ThinkTerm window is still forwarding requests after an update,
restart it. Until then, `pane:run` stops before pasting if it cannot confirm
that the terminal will acknowledge the paste. Opening a split or tab with
program options through that window can also require an explicit `PATH`
in `set_environment_variables`. Use the path for the machine that runs the
program. Opening a default shell needs no such setting.

## Running commands

`run` and `wait` give the exit status, or `nil` and the reason:

```lua
local status, why = tests:run('npm test', { timeout = '10m' })
if why == 'timed out' then
  tests:send_text '\x03'
end
```

A `timeout` is a number of seconds, or a number with `s`, `m` or `h` after it.
Without a timeout the script waits indefinitely if the shell never starts
the command, for example when a quote is left open.

`run` sends Enter only after the pane accepts the paste. If the timeout
expires while waiting for that confirmation, the text may still appear
at the prompt. Check the pane before retrying. When `run` returns an exit
status, the command's output is available even if the next prompt has
yet to appear.

Leave the pane to the script while `run` is at work there. Half a line
already typed at the prompt becomes part of the command. If another command
ran there as well, `run` gives `nil`, since the status could be that one's;
one entered at the very same moment can still pass for the script's.

A program can print the mark with which a shell reports a status, and so pass
off one of its own. Where that matters, start it with `args` and use `wait`.

`run` needs a shell that says when a command ends, which ThinkTerm's shell
integration makes bash and zsh do. The deb and rpm packages load it, and
`install.sh` prints the line to add to your shell's startup file. For the
macOS app installed any other way, the line is:

```sh
. /Applications/ThinkTerm.app/Contents/Resources/wezterm.sh
```

In bash, add to `PROMPT_COMMAND` before the integration is loaded, or in front
of what it holds in a startup file. An addition at its end, or by hand later,
can hide that a command runs or how it ended: `run` then gives a wrong status.

There is none for PowerShell and cmd. There, and to have several programs run
at once, open a pane for each with `args`, and `wait` for them:

```lua
local builds = {}
for _, folder in ipairs { 'api', 'web' } do
  builds[folder] = here:split { args = { 'make' }, cwd = folder }
end
for folder, pane in pairs(builds) do
  print(folder, (pane:wait()))
end
```

How a program ended is known for ten minutes after its pane has closed, and
for the last 128 panes to close. If one takes longer than that, wait for the
others first.

## The script itself

What follows its name on the command line is in `arg` and `...`. `require`
looks beside the script first. The rest of the configuration file's `wezterm`
module is there too, such as `wezterm.run_child_process` and
`wezterm.sleep_ms`; timers set with `wezterm.time.call_after` never fire. With
`#!/usr/bin/env -S thinkterm run` as its first line, a script can be made a
command of its own.

`thinkterm run` exits with 0, with what the script gave `os.exit`, with 1 if
the script failed (the error says on which line), 2 if it could not be read,
or 4 if no ThinkTerm server is running.
