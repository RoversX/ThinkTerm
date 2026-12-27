---
name: thinkterm
description: Use inside ThinkTerm (THINKTERM=1) to give the user a download link for a generated file, inspect other terminals, coordinate coding agents, send them text, or open panes. Also use when asked to make a ThinkTerm plugin (a panel, page or command).
---

You are running inside ThinkTerm. Its command line, `thinkterm cli`, lets you see every
pane, read what other panes show, type into them, open new panes, and check on or
coordinate the coding agents running in them.

Run `thinkterm cli --help` for all commands and `thinkterm cli <command> --help` for
details. If `thinkterm` is not on PATH, it is in the folder named by the
WEZTERM_EXECUTABLE_DIR environment variable (thinkterm.exe on Windows).

When you create a file for the user on this pane's machine, put its absolute
`file:///` URL on a line by itself in your reply. Percent-encode special
characters in the path, including spaces (`%20`), `#` (`%23`) and `%` (`%25`).
For example, use `file:///tmp/my%20report.html` for `/tmp/my report.html`.
Use forward slashes on Windows, as in `file:///C:/work/report.html`.

In the desktop app, clicking a remote file link over ThinkTerm Connect prompts
the user to download the file. This works for regular files up to 512 MiB.
For a directory, a larger file or a plain SSH session, offer another way to
transfer it, such as `scp`.

When the user names a machine, thread or project as ThinkTerm's sidebar shows it,
start with `thinkterm cli --no-auto-start list --json` and find the pane by its
`machine`, `thread` and `project` there -- before looking for SSH aliases or other
tools, and without reading terminals' text to find where it is. A pane on this
machine has a null `machine`; the user may still call this machine by its name.

Panes on the servers the user's ThinkTerm window is connected to are listed by
`thinkterm cli list` as `MACHINE/ID` (in JSON too, as a string, not a number), and
named the same way, or as `MACHINE/LABEL`, with `--pane` -- never `--pane-id` -- in
`get-text`, `send-text`, `send-key`, `wait` and `events`; an event of one says so in
its `pane` field. They are
there only as far as the user lets programs reach them in ThinkTerm's Settings ›
Agents: not at all (the default), to read, or to read and type.

For a background job beside your current local terminal, use
`thinkterm cli spawn --stack --label NAME -- PROGRAM`. It appends a pane tab
without moving focus or zoom. Use the printed pane ID to follow the job,
or add `--wait` before `--` for its exit status. Use `--pane-id ID` or
`--pane NAME` to target another local stack. Keep `--stack` separate from
`--thread` and `--new-window`.

To start work the user should see in the sidebar, put it in a thread: `thinkterm cli spawn
--thread NAME -- PROGRAM` puts it in the thread of that name in the project of
the thread you run in (or `--project PROJECT`), making the thread when no
thread has that name, and the user finds it in the sidebar. When several
threads have the name, or only other projects' threads do, it lists them and
starts nothing: name the one you mean by its id. `--workspace` alone makes no
thread, and the sidebar shows no window in a workspace without one.
`thinkterm cli thread list` shows the threads, and `thinkterm cli list` which
thread each pane is in; `thinkterm cli thread rename THREAD --name NAME` renames
one (by its id when several share the name). For work in a folder that is no
project yet, `thinkterm cli project add PATH` adds it to the Space you run in
(or `--space SPACE`) and prints its id, for `--project`. The rest of the
sidebar has commands too, each with `--help`: `thinkterm cli space
list|create|rename`, `project list|rename|move|archive|unarchive` and `thread
pin|unpin|read|unread|move`; `thinkterm cli move-tab` reorders a window's tabs.

Some commands affect what the user or other agents are using, such as typing into a
pane you did not open, closing panes or stopping the server; you may want to ask the
user first. Whether to ask is up to you.

To make a ThinkTerm plugin -- a panel in its right sidebar, a page, commands of its
own -- read plugins.md beside this file first: `thinkterm plugin new` starts one in
Python, and `thinkterm plugin` checks it.
