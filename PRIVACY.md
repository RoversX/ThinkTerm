# Privacy Policy for ThinkTerm

No data about your device(s) or ThinkTerm usage is collected by the ThinkTerm
project.

## Data Maintained by ThinkTerm

ThinkTerm maintains some historical data, such as recent searches or action
usage, in some of its overlays such as the debug overlay and character
selector, in order to make your usage more convenient. It is used only
by the local process, and care is taken to limit access for the associated
files on disk to only your local user identity.

ThinkTerm tracks the output from the commands that you have executed in
a scrollback buffer. At the time of writing, that scrollback buffer
is an in-memory structure that is not visible to other users of the machine.
In the future, if ThinkTerm expands to offload scrollback information to
your local disk, it will do so in such a way that other users on the
same system will not be able to inspect it.

## Agent chat on a phone

When you pick an attachment, the app starts uploading a copy over SSH to
`ThinkTerm_Uploads` in your account on the connected computer. This happens
before you press Send. Programs running as your host account can already
read it. Each upload gets a random prefix on the host so two messages can
keep separate copies of the same file. On Linux and macOS, the upload uses
`mktemp` to create the attachment with owner-only permissions. On Windows,
the folder's access rules apply.

Removing an unsent attachment from the composer clears the app's temporary
copy and asks the same host account to remove its copy. ThinkTerm checks the
SSH host key, location and file contents. A disconnect, an older host or a
failed check may leave the file on the computer. If all the bytes were sent
but the host never confirmed the path, the app warns you that a copy may
remain. Closing the chat can keep the draft. Sent files and files whose
delivery is uncertain stay on the host.

When you send a message, your agent can use the attachments and may send
their contents to its model provider. The ThinkTerm plugin for Claude Code
leaves image reads to Claude Code's permission system. If you approve a
request on your phone, the plugin relays your decision to Claude Code.

On Windows the plugin requests access to `127.0.0.1` to reach the chat bridge
on that computer. On macOS and Linux it uses a Unix socket and requests no
network hosts.

## Files on a phone or tablet

The Files page lists the folders and opens the files that your account on
the connected computer may read, hidden ones included. It reads them over
SSH, and only while the page is open. ThinkTerm brings what it reads to
your device and sends it nowhere else. The page cannot change, rename or
delete what is already on the computer. The app's log says why a request
failed, but not which folder or file it was for.

When you tap Terminal’s Folder, the app asks the connected computer for
the working directory of the foreground process in the selected pane.
The path travels over the existing terminal connection. The app then
lists that folder over SFTP.

Text stays in the app's memory. To show a picture, or to share or save a
file, the app makes a copy in its own temporary storage, where other apps
cannot look. It removes the copy when you close the file. A copy that you
shared or added to Photos is kept for about an hour more, because the other
app may still be reading it. On an iPhone or iPad, so is a picture that you
opened full screen, as it can be shared from there. After that hour the app
removes the copy, at the latest the next time you open the page and a file
on it. A copy that was left because the app was ended goes then too.

Before it adds a picture to Photos, the iPhone and iPad app asks for your
permission. That permission lets it add pictures, not see the ones that are
already there. On Android you choose the place in the system's file picker,
and the app asks for no storage permission. ThinkTerm keeps no record of
what you have saved or shared.

The + button puts a photo, a file or the picture on your clipboard into the
folder on show. The upload starts as soon as you pick it. The app takes
nothing out of what you pick: a photo, for example, can hold where it was
taken. If the name is taken, the new file gets a number, and the file that
has the name stays as it is. The new file gets the access rights that your
account gives new files. It stays on the computer until you remove it. The
app's temporary copy goes when the upload ends or, if the app was ended
before that, with the next upload. Cancel stops a transfer in progress.
If the computer has already saved the file, it stays there. Uploading to
a chosen folder requires hard links so another user's file cannot be
overwritten. If the connection breaks off, an unfinished
copy may stay in that folder under a hidden name that begins with
`.thinkterm-upload.`. The page does not upload to Windows computers.

## macOS and Data permissions

On macOS, when a GUI application that has a "bundle" launches child processes
(eg: ThinkTerm, running your shell, and your shell running the programs which
you direct it to run), any permissioned resource access that may be attempted
by those child processes will be reported as though ThinkTerm is attempting to
access those resources.

The result is that from time to time you may see a dialog about ThinkTerm
accessing your Contacts if you run a `find` command that happens to step through
the portion of your filesystem where the contacts are stored. Or perhaps you
are running a utility that accesses your camera; it will appear as though
ThinkTerm is accessing those resources, but it is not: there is no logic within
ThinkTerm to attempt to access your contacts, camera or any other sensitive
information.

## Update Checking

By default, once every 24 hours, ThinkTerm makes an HTTP request to GitHub's
release API in order to determine if a newer version is available and to
notify you if that is the case.

The content of that request is private between your machine and GitHub. The
contributors to ThinkTerm cannot see inside that request and therefore cannot
infer any information from it. The request is anonymous: it carries no
credentials unless you set `THINKTERM_UPDATE_TOKEN` yourself, which is only
useful for reaching a private fork. (The `install.sh` script, which you run
by hand, honours `GITHUB_TOKEN` for the same purpose; the app never reads
that variable.)

If you wish, you can disable update checking by setting
`check_for_updates = false`.

## Browser Access

ThinkTerm's multiplexer can serve a browser client, so that a phone or
another machine can open the terminals running on this one. It is off
unless you turn it on: no port is opened until a `web_servers` entry is
configured, or until you switch one on in Settings → Web or with
`thinkterm cli web-server on`. Nothing about it reports anywhere. The
page, its JavaScript, its wasm and its fonts are all served by your own
machine, the page makes no request to any third party, and no usage of it
is collected.

A browser is admitted by a web token that you mint yourself with
`thinkterm cli web-token mint`. A token is a login as your user on that
machine: anyone holding it can open a shell and read every pane, so treat
it like an ssh key. The page takes it out of the address bar as soon as it
loads and keeps it in that tab's `sessionStorage`, which the browser
discards when the tab closes.

While a listener is on, ThinkTerm keeps two things on the local disk,
for your user, and sends neither anywhere. On Linux and macOS both are
written readable by their owner alone. Windows has no equivalent to set:
they take the permissions of the directory they land in, which for a
default user profile is you, SYSTEM and the Administrators group, and
nobody else. An administrator of the machine can therefore read them --
though an administrator can read the terminals themselves and does not
need either file to do it. The certificate is kept in the local half of
the Windows profile, which a domain with roaming profiles does not copy
to its profile server, so the private key stays on this machine. A copy
an earlier version left in the roaming half is moved out of it -- unless
the two copies differ: then both are kept where they are, and the
listener does not start until one of them is removed. The token file is
wherever `token_file` points, and roams only if that is inside the
roaming half (`%APPDATA%`).

The first is the tokens, and only if a `token_file` is configured: unset
means memory only, and restarting the server forgets every token. What is
written for each is its id, the name you gave it, a sha256 digest of the
token -- never the token itself, so a copied file admits nobody -- when it
was created, when it expires, when it was last used, and a coarse
description of the browser that last used it, taken from the User-Agent it
sent ("iPhone · Safari"). No address of any device that connected is
recorded, and the server's log names the token that was admitted rather
than who used it.

The second is a self-signed certificate and its private key, under
`web-tls/` in ThinkTerm's data directory (`~/.local/share/thinkterm` on
Linux, `~/Library/Application Support/thinkterm` on macOS) -- on Windows
in its local data directory, `%LOCALAPPDATA%\thinkterm`, rather than the
roaming one. It is made
only when you bind a listener off loopback without supplying a certificate
of your own, and it names the machine's hostname and every non-loopback
address it has, so that a browser reaching it by any of them lands in a
secure context. Those names are shown to whoever connects to that port,
which is what a certificate is for; nothing else is in it.

The browser keeps your own choices for that page -- language, theme, font
size, colour scheme, the Space it was showing, panel widths, recent
palette picks -- in its `localStorage`, on your device. Clearing the
site's data forgets them.

## Third-Party Builds

The above is true of the ThinkTerm source code and the binaries produced by
ThinkTerm's release workflow and made available from
https://github.com/RoversX/thinkterm/.

If you obtained a pre-built ThinkTerm binary from some other source, be aware
that the person(s) building those versions may have modified them to behave
differently from the source version.
