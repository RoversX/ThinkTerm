# Agent Status Protocol

ThinkTerm can track the state of coding agents (Claude Code, CodeBuddy
Code, Codex, Oh My PI, Pi, OpenCode, …) running in its panes:
**working**, **blocked** (waiting for a user decision), or **idle**. The
state feeds the thread status indicators in the left sidebar and the
Agents panel in the right sidebar (Settings → Agents → *Agent Panel*,
off by default).

Detection arbitrates three signal layers, strongest contract first:

1. **The `THINKTERM_AGENT` user var** — the agent (or a hook script acting
   for it) reports identity, session, and state itself. This is the
   public protocol described below, and the only layer that survives any
   UI redesign of the agent.
2. **Screen rules** — herdr-compatible TOML manifests matched against the
   pane's live screen tail and OSC title/progress. Bundled rules can be
   overridden per agent by dropping a manifest into
   `~/.config/thinkterm/agent-detection/` (the `id` *inside* the file
   selects which bundled manifest it replaces; the filename is
   ignored) and pressing *Reload detection rules* in the Agents panel.
3. **Native escape sequences** — OSC 9;4 progress and the leading
   title-spinner marker; also the entire behavior when the feature toggle
   is off.

A matching screen rule outranks the contract's *state* (never its
identity): reporters commonly miss the "user pressed Esc" and "permission
prompt cancelled" transitions, and both end with the screen visibly idle.

**Identity is arbitrated the other way around.** A live foreground
process that matches a manifest is ground truth for *what is running
now* and always wins; a user var is a message from the past and never
overrides it. A contract establishes identity only while its emitter is
provably alive — while the pane's foreground process-group leader is
unchanged since the contract was last emitted — so a var left behind by
an exited agent cannot classify whatever runs in the pane next. In
short: *process identity > contract identity*, but *screen state >
contract state*.

Screen-derived transitions out of **blocked** and from **working to
idle** are debounced: they publish only after ~450 ms of consistent
observations (three 150 ms rechecks, 700 ms hard cap), because TUI
redraws are not atomic and a half-drawn frame must not replay
notifications. Contract-reported transitions bypass the debounce —
an explicit report is not a guess.

## Reporting state from your own agent

Emit one escape sequence to your own stdout/tty whenever your state
changes:

```
ESC ] 1337 ; SetUserVar=THINKTERM_AGENT=<base64(value)> BEL
```

For example, from a shell:

```sh
v="v1;agent=my-agent;state=working;session=$SESSION_ID;ts=$(date +%s)"
printf '\033]1337;SetUserVar=THINKTERM_AGENT=%s\007' \
  "$(printf %s "$v" | base64 | tr -d '\n')"
```

The sequence renders nothing and moves no cursor, so it is safe to
interleave with TUI output. It works over ssh and ThinkTerm multiplexer
domains: whichever terminal owns the pty parses it, and ThinkTerm mirrors
the value across mux connections automatically.

### Value grammar (version 1)

```
v1;agent=<id>;state=<working|idle|blocked>[;session=<id>][;pid=<n>][;ts=<unix-seconds>][;ended=1]
```

- `v1` — grammar version; unknown major versions are ignored entirely.
- `agent` (required) — a short stable identifier, e.g. `claude`, `soul`.
- `state` (required) — `working`, `idle`, or `blocked`. Anything else
  parses as *unknown* and does not drive the indicators.
- `session` — your native session id, reserved for session restore.
  May be empty.
- `pid` — accepted for forward compatibility; currently ignored.
- `ts` — emission time as unix seconds. A non-idle report older than six
  hours stops counting as a state authority (panes on a mux server can
  outlive the sessions that wrote to them), and a timestamp more than
  five minutes in the future is treated the same way — a fast clock
  must not make a report eternally fresh. On panes where ThinkTerm can
  never observe your process (ssh, tmux and serial panes), that same
  six-hour window also retires your *identity*: it is the only signal
  left that you may have crashed without saying `ended=1`. If your
  session can legitimately sit non-idle longer than that (an approval
  prompt waiting overnight), re-emit your current state periodically —
  any re-emission resets the window. Idle reports and reports without
  `ts` are trusted indefinitely.
- `ended=1` — the session is over. While your process is still the
  pane's foreground leader the flag is ignored (a live process outranks
  its own farewell); once the process exits, the pane stops being
  classified entirely.
- Unknown keys are ignored, so the grammar is forward-extensible.

Send `working` when a turn starts, `idle` when your agent is ready for
input, `blocked` the moment you show an approval/question prompt, and the
appropriate state again when the prompt resolves — including when the
user cancels or interrupts. If your runtime observes every one of those
transitions (it is your own event loop, not an external hook API), your
reports are complete and ThinkTerm needs no screen rules for you at all.

## Claude Code integration

Screen rules only — there is nothing to install for status. An earlier
design shipped a Claude hooks installer that reported state through the
hooks API's `terminalSequence` field; that field rejects OSC 1337 outright
(Claude Code's documented security allowlist admits only the bell, OSC
0/2 titles and CSI styling), so the channel can never carry the
`THINKTERM_AGENT` variable and the integration was removed.

Session identity, for resuming, travels the other way: the SessionStart
hook `thinkterm skill setup` installs (`thinkterm cli agent context`)
reads the session id from the hook's input and writes an OSC 7577
Program Resume report for the Claude process straight to the pane's
terminal, signed with the pane's `OSC7577_TOKEN`. When the pane comes
back after ThinkTerm quits, the machine restarts or something crashes,
its shell starts as usual and runs `claude --resume <session>` at its
first prompt. Launch flags are not carried over. It is off until turned
on (Settings, or `thinkterm cli resume-programs on`), for panes opened from
then on. Nothing is reported for `claude -p`, outside a ThinkTerm pane, or
where the pane gave no token (the switch is off, or the pane is not a plain
local one).

## CodeBuddy Code integration

Screen rules only — there is nothing to install. CodeBuddy Code reports
its run state through its OSC 0 title, which it rewrites whenever the
state changes: while a turn runs the title starts with one of ten Braille
spinner frames it advances every 200 ms, and when the turn ends the same
prefix becomes a static idle marker. Its npm shims (`codebuddy`,
`codebuddy-code`, `cbc`) are `#!/usr/bin/env node` scripts, so the pane's
foreground leader is the runtime and the agent is identified from the
shim path in `node`'s argv. Both directions of the title marker are used:
the spinner frames read as **working** and the static marker as **idle**,
so on the common path nothing has to be inferred from redrawn content at
all. Screen rules cover what the title does not speak for — the thinking
heading and MCP startup, both of which run before the title moves — and
both of its dialogs read as **blocked**: the permission prompt, which
always numbers its choices and offers "1. Yes", and the
`AskUserQuestion` panel, whose footer offers "Enter to select" beside
"Esc to cancel" for as long as it is open (its free-text row cannot be
used for this, because it turns into the user's own text as they type).
The turn's spinner stays on the title while either dialog waits, so both
blocker rules outrank the title's working rule.

Identity needs process visibility. A pane whose foreground program is
`ssh` only sees `ssh`; CodeBuddy runs on the remote host, so a bare SSH
pane gets no row (the same holds for any agent identified by its
process). Run it in a mux-domain pane — detection then happens on the
host that owns the pane and the state is mirrored to the client — or
have the agent report `THINKTERM_AGENT` itself, as OpenCode does.

## Oh My PI (OMP) integration

Screen rules plus native OSC 7501 — there is nothing to install. OMP
(`omp`, npm `@oh-my-pi/pi-coding-agent`) is a Pi fork that reports its run
state twice: it writes the OSC 7501 root record
(`state=working/idle/blocked:app=omp`), which ThinkTerm consumes
directly, and it carries the same state in its OSC 0 title. The title is
`π > …` when it is your turn, `π <spinner> …` while a turn runs, and
`π ! …` when it is waiting on you; the spinner follows
`tui.titleSpinner` (Braille by default, with pulse, dots, and ASCII line
alternatives; under WSL it is a static `:`). The manifest reads all of
them.

The title is not just a duplicate of the report. OMP's shell tool emits
nested OSC 133 command markers, and ThinkTerm reads the `133;A` marker as
the pane shell's prompt and retires the OSC 7501 record — the same thing
it does when a real shell gets its prompt back. Without a second signal
the row would disappear for the rest of the turn and return only when
OMP reported idle again. The process name and the title keep the pane
identified and classified through that gap. Keep `tui.titleState` on (the
default); with it off the title is `π: …` and only OSC 7501 can classify.

As with every process-identified agent, a bare SSH pane gets no row: the
local pane's foreground program is `ssh`, not `omp`. Run OMP in a
mux-domain pane — detection happens on the host that owns the pane — or
on the machine that owns the pane.

## Screen-rule manifests

Bundled manifests live in the ThinkTerm source under
`mux/src/agent_status/manifests/` and are sourced from the
[herdr](https://github.com/herdrdev/herdr) project (Apache-2.0), except
`codebuddy.toml` and `omp.toml`, which are authored here because herdr
has no manifest for those agents. The format is herdr's agent-detection
manifest format; a user override for an agent replaces the bundled file
of the same id wholesale.

The `osc_title` and `osc_progress` regions see only what the application
actually emitted: both are empty until an OSC title / OSC 9;4 progress
report arrives, and they are cleared when the pane's agent changes.
Display fallbacks (the process-name tab title, an assumed "no progress")
never reach the rules, so an idle rule like `regex = ['\S']` on
`osc_title` cannot match a pane whose app never spoke.
