# Windows computers as hosts

The desktop app, `thinkterm tui` and the phone reach a Windows computer that
runs ThinkTerm as they reach any other host on ThinkTerm Connect: its threads
and panes, the files panel and its search, uploads, tab icons, Server Status
and the phone's chat with an agent.

The computer is reached over SSH. Once a device has signed in, the session
server also opens a UDP port for [QUIC](quic.md), as on any other host: the
first one free from 60000 to 61000, on the address the SSH connection arrived
at. Windows' firewall may ask whether to let it in; where it is not, the
connection stays on SSH. `quic_server.enabled = false` in that computer's
configuration keeps the port closed. Nothing else of ThinkTerm's listens on the
network there.

This page says what the computer needs, what is run on it, and what is
different from a host with a Unix shell.

For a computer that also boots into Linux, see
[two operating systems at one SSH address](ssh-host-identities.md).

## What the computer needs

- **An SSH server.** Windows has one as an optional feature, OpenSSH Server
  ([how to turn it on](https://learn.microsoft.com/windows-server/administration/openssh/openssh_install_firstuse)).
  For an account in the Administrators group it reads the allowed keys from
  `%ProgramData%\ssh\administrators_authorized_keys`, not from the person's own
  folder.
- **ThinkTerm, installed on that computer.** The installer puts it on the PATH,
  which is where it is looked for. A ThinkTerm unpacked from the zip works once
  its folder is on the PATH. After an install for all users, restart the
  `sshd` service or the computer: the SSH server keeps the PATH it was started
  with.
- **ThinkTerm opened there once since the person signed in**, with **Settings >
  General > Session server** on, as it is for a new install. Opening it starts
  the session server, which keeps running when the windows are closed, until the
  person signs out.

The session server is never started over SSH there, as it is on other hosts. One
started from an SSH session has that session's sign-in: no desktop to show a
window on, and with a key no way to the person's network drives. The ThinkTerm
they open next would take that server for its own. A device that finds none says
to open ThinkTerm on the computer.

ThinkTerm is not installed or updated there over SSH either: its own installer
and its own updates do that. One too old to know a command below is said to need
the update.

## How it is asked

An SSH command is run by the login shell, which on Windows is `cmd` or
PowerShell. Neither reads the scripts a host with an `sh` is given. So the first
question asks which kind it is, and a Windows computer is then given one plain
command at a time, which names the program and holds nothing either shell reads a
meaning into: a file's name, a folder or a search goes in hex. A name chosen by
someone else is written into a command only for a host that named itself a Unix,
and quoted there so that `sh`, bash, zsh, fish and tcsh all read it as it is.

Where nothing has asked yet, `uname -s` is asked first:

- by the files panel, before the first search or panel command of a connection;
- by the phone, before an upload to a host whose remote command was set by hand;
- before ThinkTerm is installed or updated on a host. One that gives no name is
  asked `cmd /c ver` too, which only a Windows computer answers.

| For | Runs | For how long |
| --- | --- | --- |
| Everything in the terminal | `thinkterm cli ... proxy` | the connection |
| Moving it to [QUIC](quic.md) | `thinkterm cli ... quic-creds` | one answer |
| The files panel | the SSH server's own SFTP | while it is in use |
| The search in it | `thinkterm list-files` | 20 seconds at most |
| An upload from the phone | `thinkterm host upload`, `upload-remove` | that file |
| The desktop's tab icons, on the phone | `thinkterm host tab-icons`, `tab-icon-files` | one answer |
| [Server Status](server-status.md) | `thinkterm host stats`, `processes` | about a minute, again while the page is open |
| The chat page | `thinkterm cli ... agent chat` | while the chat is open |

Each runs with the rights of whoever signed in over SSH and does nothing they
could not do there by hand. `thinkterm host` answers only what is in the table:
`upload` writes only into `ThinkTerm_Uploads` in the person's own folder, never
over a file. Temporary files go in its `.thinkterm-upload-staging` subfolder.
Only generated temporary names in that subfolder are checked for abandoned
uploads. `upload-remove` removes only files directly in the uploads folder.
For an unsent chat attachment the phone also requires a matching SHA-256
digest. If an older host cannot check it, the phone reports that the file
may remain and never retries without the check. `tab-icons` prints that one
part of the settings and `tab-icon-files` only files named by their hash.

A login shell that is neither `sh` nor Windows' (fish, tcsh) is told apart by the
same question. The scripts are then run by the `sh` beside it.

## The chat

The phone's chat works with Claude Code, Codex, Pi, Oh My Pi and OpenCode that
run in a pane on Windows itself. Soul has no Windows version. An agent inside WSL
is not reached from Windows.

Elsewhere ThinkTerm's bridge talks with Claude Code's plugin and Pi's extension
through a Unix socket, which programs on Node do not have on Windows. There it is
a port of the computer's own, on `127.0.0.1`, which no other computer reaches:

- With Claude Code, `thinkterm cli agent chat` listens while the chat is open.
  With Pi and Oh My Pi the extension listens, for as long as the agent runs in a
  ThinkTerm pane.
- Windows picks the port. Its number and a key of 256 random bits are in a file
  under `%USERPROFILE%\.local\state\thinkterm\agent-chat`, a folder made for the
  person alone, which other accounts cannot read, administrators aside. One that
  was there before is closed to them as well. There is a new key each time, and
  it is never logged.
- Pi and Oh My Pi pass the key over standard input to the local
  `thinkterm host pi-note` helper. It creates the file with its own private
  access list. If Windows cannot protect the folder or file, the extension
  closes the listener. Reload an older extension to use this protection.
- Other accounts of the computer can connect to such a port, so nothing is told
  or taken without the key. Claude Code's plugin signs each request with it, and
  the bridge each answer (HMAC-SHA256, with a new random word each time), so the
  key never goes over the port. Pi's bridge asks Windows whether the port is that
  Pi's, and the Pi the person's own, before it shows the key.
- What Claude and the person say never goes from the plugin to the port: another
  program could have taken it since the bridge ended. The plugin leaves it in a
  file in that folder and names the file in its request; the bridge reads it and
  removes it. What is typed on the phone comes to the plugin in an answer, only
  to a request that was signed.
- Connections that have not shown the key are few at a time and closed after 5
  seconds.

ThinkTerm adds `127.0.0.1` to the Claude plugin's network permissions only
when installing it on Windows. On Linux and macOS the list is empty and the
plugin ignores port files. Claude Code decides whether it can read an image
sent from the phone. Update the plugin and reload it in existing sessions
for these changes to take effect.

To find the agent in a pane, the Windows bridge checks the process owner
before requesting arguments and environment variables. The process library
reads the environment as a block. The bridge keeps the pane identifiers and
only the settings needed by the selected agent, which can include the
password used to connect to a local OpenCode server.

When `HTTPS_PROXY`, `HTTP_PROXY` or `ALL_PROXY` is set, Claude Code sends what it
asks of the computer's own ports to that proxy too, though never what it asks of a
Unix socket. Nothing of the chat goes through a proxy: the bridge listens on such
a socket beside the port, behind the same key, and with a proxy set the plugin
asks nothing of the port and uses the socket alone. If that does not answer, the
chat says so and names the variable: add `127.0.0.1` to `NO_PROXY`, after a comma
or a space, where Claude Code is started, and the port is used.

A permission prompt that comes while no phone is connected waits for one for a
time, as elsewhere, and one a phone was shown can still be answered after that
phone's chat closed and another opened. What waits is a `powershell.exe` from
Windows' own folder that only sleeps.

A long history goes to the bridge in pieces. A ThinkTerm from before this page
puts none together: the plugin gives it each part whole, up to the 4 MiB Claude
Code lets a plugin send, and leaves out what is longer, a history with several
large pictures. It is there once the chat is opened with the newer ThinkTerm.

## Limits

- A chat can open a file on a network share only when the agent works on that
  share. Automatic thumbnails skip shares. File previews, thumbnails and
  overwrite checks skip symbolic links, junctions and other reparse points,
  including those in parent directories. They also skip drive letters that
  Windows cannot identify as local volumes. This can hide previews for local
  links and cloud files.
- If the pane reports no usable folder, ThinkTerm looks for a single Codex
  process in that pane before matching conversations by folder. Without
  a known folder, only a conversation matched to the pane's Codex UI port
  can open.
- With a home folder on a network share there is no chat with Claude Code, which
  lets a plugin read nothing on a share.
- The files panel does not show a project on a network share.
- Characters Windows does not take in a file's name, or that its shells read a
  meaning into, become `_` in an upload's name, and a long name is cut. A new
  name typed in the files panel that Windows does not take is refused.
- A path that a shell on Windows would read part of as a command is not typed
  into a terminal there. The file is on the computer all the same: the upload's
  card says so and has the path to copy, and the phone says so with the path.
- With a remote command set by hand for the computer, the phone shows no tab
  icons of its desktop and no Server Status. It needs none: left empty, ThinkTerm
  is found by itself.
- With PowerShell as SSH's login shell, a profile that prints something, or a
  policy that has PowerShell keep a transcript, changes what ThinkTerm sends, and
  the connection fails. `cmd`, which it is unless set otherwise, has neither; an
  `AutoRun` command in its registry key that prints, as `chcp 65001` does, breaks
  the connection the same way.
- A plugin's panel cannot run commands on a Windows host.
- The files panel shows a Windows host's folders as `/C:/Users/...`. A path
  copied from it is as Windows writes it, `C:\Users\...`.
- Codex's background service needs a `CODEX_HOME` short enough for a socket's path
  (108 bytes with what follows it).
- The hook that `thinkterm skill setup` adds for a session's start is not on
  Windows yet.
