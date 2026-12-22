# QUIC for ThinkTerm Connect

A host on ThinkTerm Connect keeps its sessions in its own mux server, and the
desktop reaches that server over SSH. With QUIC, the desktop still signs in
over SSH, then moves the connection to QUIC, over UDP, when the host's
ThinkTerm offers it. A lost packet then holds up less, a change of the
laptop's address need not end the connection, and coming back after a drop
takes a couple of round trips instead of a new SSH sign-in. When UDP does not
get through, the connection stays on SSH, as it always was.

This page says when QUIC is used, how to turn it off, what it lets in, and
what it keeps.

## When it is used

On by default, for a host that:

- is on ThinkTerm Connect, in the desktop app or `thinkterm tui`;
- is reached directly over the system's network: no jump host, no
  `ProxyCommand` or `ProxyJump`, no `BindAddress` or `BindInterface`, and not
  over a WireGuard tunnel, nor over the built-in tailnet unless the desktop
  has QUIC turned on for it (see "Over the built-in tailnet");
- has SSH agent forwarding disabled, so the remote session does not need a forwarded agent socket;
- runs a ThinkTerm that has it, with QUIC left on there (see below).

When the host's SSH config keeps it on SSH, its **Session** settings say
which option does.

The desktop looks up the host's names in parallel and tries addresses as
they arrive, respecting `AddressFamily`. QUIC gets a head start of 1.2
seconds from the time SSH returns the credentials. This includes DNS, so a
slow lookup for an alternate name delays neither a working address nor the
SSH proxy. After that head start the desktop starts the proxy on the same
sign-in. The first connection to succeed carries the session. The desktop
closes any QUIC connection that comes up after SSH has won.

When QUIC fails, even after SSH got there first, no connection of the
app tries QUIC for that host again for 10 minutes, then 20, and so on up to
8 hours. A connection over QUIC whose session never gets going, or ends
within 15 seconds without the host saying why, counts as a failure too. So
does a host whose ThinkTerm is older, which answers that it does not know
the request. Finding the host's mux server stopped does not: QUIC is asked
for again once one is running.

The QUIC dial timeout covers DNS or contacting the built-in tailnet node,
the handshake and opening the first stream. The desktop keeps the original
SSH sign-in until it has registered
with the mux server and read the pane list. If QUIC drops during that first
attach, the desktop tries the SSH proxy once, on the same sign-in if possible.
If the host stalls while opening the credentials channel or sending the
response, the desktop closes that SSH session and signs in again for the proxy.
The SSH proxy channel has 20 seconds to open. If it stalls while competing
with QUIC, the desktop closes the stalled SSH session even if QUIC has
already connected. If both attempts fail and the proxy timed out, the
desktop tries the proxy once more on a fresh sign-in.

Opening a QUIC stream alone never resets the retry delay. The mux session
must become usable and last at least 15 seconds.
A server refusal or a version mismatch still goes through the usual error
or update flow. When the same client switches between QUIC and SSH, it
keeps control of its tabs even if the previous connection is still open.
Closing that old connection later leaves the new one in control. If the
owner has already disconnected, the same user returning on the same
device can resume typing. An active owner on another device keeps control.

The host must let UDP in on its QUIC port: the first one free from 60000 to
61000, unless set otherwise. A firewall that lets only SSH in keeps the
connection on SSH.

## Turning it off

For one host: **Remote Hosts → the host → Session → Use QUIC when
available**. It takes effect at the next connection. For a host in your
configuration:

```lua
config.ssh_domains = {
  {
    name = 'lab',
    remote_address = 'lab.example.com',
    multiplexing = 'WezTerm',
    quic = 'Off',
  },
}
```

On the host, for everyone:

```lua
config.quic_server = {
  enabled = false,
  -- When on, the UDP ports to listen on: the first one free in a range from 1 to 65535.
  min_port = 60000,
  max_port = 61000,
  -- When on, whether to listen through the built-in tailnet too (see below).
  over_tailnet = true,
}
```

Turned off, the host's mux server closes every QUIC connection at once, at
the next configuration reload, and forgets every key it let in. Their
desktops go back to SSH, and leave QUIC alone for a while. Changing the ports
closes a port outside the new ones; its desktops come back through SSH, to a
port inside them.

## Over the built-in tailnet

Turned on on the desktop, a connection signed in to a host through the
[built-in tailnet](tailnet.md) moves to QUIC through it too, and every
datagram goes through the tailnet's node: none goes over the system's
network, or around the tailnet.

On the desktop it is off by default. Turn it on in **Remote Hosts →
Tailscale settings → QUIC → Use QUIC for hosts in the tailnet**. It takes
effect at the next connection. In `thinkterm tui`, or to set it in the
configuration file instead:

```lua
config.quic_over_tailnet = true
```

Once the switch has been used, the desktop app follows it, not this option.
The phone apps have a switch of their own, also off by default (see "On the
phone").

On the host it is on by default, when its built-in tailnet takes SSH in
(`thinkterm tailnet up --serve-ssh`): its mux server then listens for QUIC
through the node, at the host's address in the tailnet. To keep the
desktops that sign in that way on SSH:

```lua
config.quic_server = {
  over_tailnet = false,
}
```

Turned off, the mux server closes what listens through the node, at the
next configuration reload, and those desktops go back to SSH, through the
tailnet as before. What listens at the host's own addresses stays.

If a host stays on SSH with the switch on, its end may not offer QUIC: its
ThinkTerm is older, or it has `quic_server.over_tailnet` or
`quic_server.enabled` set to `false`. Or the tailnet's access rules may not
let UDP through to its QUIC ports (see below).

With the switch on, you can still turn QUIC off for an individual tailnet
host in **Remote Hosts → Session**.

A host on the Tailscale app needs nothing set: its mux server listens at its
tailnet address, as on any network. Neither does a desktop on the Tailscale
app: to it, the host is on the system's network.

SSH still decides who gets in, as above, and the keys are checked as above.
The host answers with its address in the tailnet. The desktop's node sends
there only once that is the address the tailnet has for the host's name, as
the SSH config gives it, and to no other address; the host's name is not
looked up on the system's DNS. The datagrams leave from a port of the
desktop's own tailnet address, and the host sees each one come from there, so
its checks of where a handshake comes from hold as on any network.

QUIC goes the way the tailnet's traffic goes: straight between the two
machines where they can reach each other, else through the tailnet's relay
servers, which is slower. Its packets keep to 1200 bytes, inside the
tailnet's 1280-byte MTU.

The tailnet's access rules must let the desktop reach the host's QUIC ports
over UDP, 60000 to 61000 unless set otherwise. A rule that lets only port 22
in keeps the connection on SSH. A listener sending replies does not exempt
that client from later changes to the access rules.

Turned off on the host, at the next configuration reload its mux server
closes what it listens at through the node, and the QUIC connections there.
Their desktops go back to SSH through the same tailnet, and leave QUIC alone
for a while. QUIC over the host's own network goes on.

When QUIC fails, the connection goes on over its SSH through the same
tailnet, and waits as after any failure. What the host said, and how long
QUIC waits after failing, are kept apart from the same host reached another
way.

## What it lets in

SSH decides who gets in. Nothing listens for QUIC until a desktop signed in
over SSH asks for it:

1. The desktop makes a key pair for the host, in memory, and runs
   `thinkterm cli quic-creds` over its SSH session with the public key.
2. The command registers directly on the mux server's local socket. Requests
   via `cli proxy`, including the web relay, and requests from QUIC, TLS or
   web clients cannot admit keys. A program running on the host can, as it
   can add an SSH key (see "Taking access away"). The server lets the key
   in, opens a UDP port on the address the SSH connection arrived at, and
   answers with the port and its own public key, over the same SSH session.
3. The desktop connects to that port and accepts that server key and no
   other. The server accepts only keys it let in. A key nobody let in is
   turned away in the handshake, before the mux protocol is read.

The port takes a few handshakes from one address at a time. When many are
under way, a new one must first show it receives at the address it sends
from, so a flood sent in someone else's name holds nothing up for them.

Both keys are Ed25519 raw public keys (RFC 7250), compared exactly: there are
no certificates, names or authorities. The connection uses TLS 1.3 only,
with the X25519MLKEM768 key exchange only, so a recording of the traffic
stays safe from a future quantum computer. There is no 0-RTT and no session
resumption: every connection proves both keys again.

A desktop in over QUIC may do what a desktop in over the TLS port may. Like
that one, it cannot open a listener that the rest of the network can reach.

## What it keeps

Both ends keep their QUIC keys and reconnect state in memory. Neither
private key is written anywhere.

The host's mux server keeps each key it let in while a connection made with
it is open, and for 24 hours after the last one closed, at most 64 keys.
Once none is left, it closes the port, and its own key goes with it. A mux
server that restarts has a new key and has let nobody in.

The desktop keeps what the server said for the same time, counted from when
it last heard from the server, less ten minutes. A reconnect within that time
comes back over QUIC without SSH. If the server turns it away, the desktop
signs in over SSH again and asks anew. If nothing answers, it signs in over
SSH, asks too, and tries QUIC again with the answer: a server that went away
without a word, killed or on a machine that restarted, answers with a new
key. Where UDP does not get through, that try fails as well, and QUIC waits
as after any failure.

Such a reconnect waits up to 3 seconds for an answer. If the last SSH
sign-in asked nobody anything, it does not wait that long: once a head start
is over, the desktop signs in over SSH beside it, and the first to get
through wins. The last sign-in must have used keys alone, with no password,
second factor, passphrase or host key question. The desktop checks the
current SSH configuration and key files again before starting a background
sign-in, so adding a security key cannot trigger an unexpected PIN or touch
request during the race. The head start is 1.2 seconds, or
three times the last connection's round trip and 50 ms more where that is
longer. A host whose sign-in may need someone gets no second sign-in it
might not need: its reconnect waits the 3 seconds, as before.

A host signed in to with a password alone is the exception: its desktop
signs in over SSH on every reconnect, as before, and keeps that SSH
connection open beside QUIC for
[Connect reverse access](connect-reverse-access.md). If a reverse access
channel fails to open within 5 seconds, the desktop closes the stalled SSH
connection. When that SSH connection ends, the desktop closes QUIC too
and signs in again, asking for the password unless it is stored.

The SSH session of any host QUIC may carry sends a keepalive every 30
seconds, unless the SSH config sets `ServerAliveInterval`, so that a NAT does
not drop it while QUIC carries everything. A host set to the `Ssh2` SSH
backend sends none: that backend has no keepalive.

A mux server that stops, or hands its sessions to a newer one when ThinkTerm
is updated, tells its QUIC desktops so. They come back through SSH at once,
to whichever server is there then.

## Connection logs

Each connection attempt has a temporary number such as `QUIC #3`. The
client and server assign their own numbers independently. A reconnect
gets a new one, and the count starts over when the process restarts.

QUIC diagnostics keep timings, round-trip estimates, failure categories,
retry counts, backoff and SSH fallback events. They omit login names,
addresses, ports, keys, command lines and remote error output. To look
into a problem, set `WEZTERM_LOG=debug` where ThinkTerm and its mux server
start: the debug lines then say what went wrong in full, addresses and
remote error output included. A phone never keeps debug lines. The SSH
session used to request QUIC credentials skips native packet tracing. The
connection window can still show the host and the key it asks you to
verify.

## On the phone

The Android and iPhone apps move a connection to QUIC as the desktop does,
when the host's ThinkTerm offers it. It is on by default since 0.7.2. To turn
it off, go to **Settings → Connection → Use QUIC When Available**; a phone
where it was turned off before keeps it off. It takes effect at the next
connection. While QUIC carries a connection, the host's line in the host
list and on its page ends in "QUIC".

The app tries QUIC for a host it reaches straight over the phone's own
network. A host it reaches through its own tailnet moves to QUIC only with
a switch of its own on, as below. A host behind a jump host, or one with a
remote command of its own, stays on SSH. A host on the Tailscale app is on
the phone's network, as on the desktop.

QUIC through the app's own tailnet is off by default. Turn it on in
**Settings → Connection → Use QUIC for Hosts in the Tailnet**. It works only
with **Use QUIC When Available** on, and takes effect at the next
connection. The host's end is as for a desktop (see "Over the built-in
tailnet"): its mux server must listen for QUIC at its address in the
tailnet, through its ThinkTerm's own node or, on the Tailscale app, as on
any network. The tailnet's access rules must let UDP through to its QUIC
ports.

SSH decides who gets in, through the app's node, and the host answers with
its address in the tailnet. The app sends there only once its node has that
address for the name the app signed in at, and every datagram goes through
the node. That name is not looked up on the phone's DNS, and no datagram
goes over the phone's own network around the tailnet.

While the app's own tailnet is on, and **Connect through the Tailscale app**
is off, QUIC over the phone's own network keeps away from the tailnet's
machines, as SSH does. It skips any of a host's names and addresses that
the node reaches: a name in the tailnet, a machine's name, the address of a
machine the node lists. It also skips such an address when the phone's DNS
gives it for one of the host's other names. So with the Tailscale app
running as well, QUIC does not go around the app's node through it.

While the node is starting, for up to 15 seconds, or is being made anew, it
cannot tell yet. QUIC then skips every address in the tailnet's ranges,
100.64.0.0/10 and fd7a:115c:a1e0::/48. It also waits for the node before it
looks up the host's names, for at most the 3 seconds it has to look them
up. It does not wait for the name SSH has just reached the host by over the
phone's own network: the phone's DNS has had that one already, and a host
outside the tailnet goes over QUIC as it would without one. An address in
those ranges that none of the node's machines has belongs to another
network, and QUIC tries it over the phone's own network, as SSH reaches it
there.

What a host said for reconnects is kept for the way the connection went,
through the node or over the phone's own network, for the addresses the host
had in the app then, and for the host key approved then. A reconnect goes the
same way while that way is still open to it. When the host's addresses are
edited, what it said goes, so no reconnect uses an address taken off the
host. When the app's own tailnet settings change, for one when it is turned
off or **Connect through the Tailscale app** is switched, the app forgets
what every host said. When a host's key is forgotten, what that host said
goes with it, also when the key is forgotten in the host list with no
connection to the host open. Each time the next connection signs in first
and asks again. A reconnect that is dialing QUIC while the key is forgotten,
or while those settings change, does not use that QUIC connection, even when
the host answers: the app closes it, and the sign-in over SSH beside it goes
on.
A reconnect that signs in another way than last time asks again over SSH,
for the way it signed in, unless QUIC already carries it.

When the node turns down a UDP port, the connection goes on over SSH
through the same node at once. When QUIC does not answer through the node,
the connection goes on over SSH through the same node after the head start
described below. Either way QUIC through the node then waits as after any
failure, apart from QUIC to the same host over the phone's own network.

When the node is made anew, as after a network change, a QUIC connection
through it ends at once, not after QUIC's idle timeout, with "the tailnet's
node stopped" as the reason. SSH through the old node ends with it, and the
app reconnects through the new one. What the old node took with it does not
count against QUIC: a connection, unless the host had left it unanswered for
15 seconds, a QUIC dial, or the question to the host over SSH before one.
When the node is made anew while QUIC asks it for a UDP port, the app asks
the new node once, as SSH through the node does.

After signing in over SSH, the app asks the host for QUIC as the desktop
does, with the same 1.2-second head start before it starts the SSH proxy
beside it. The proxy counts as started once the host says it runs it.
Failures, the wait after them and what the app keeps follow the desktop's
rules, with these differences:

- The SSH session stays open beside QUIC. It carries uploads, the chat,
  Server Status and the tab icons. A network change ends it while QUIC moves
  to the new network. When it ends, the app signs in again at once. If the
  sessions keep ending soon after they start, the app signs in again only
  when one of those needs the session. A host signed in to with a security
  key is signed in to again only when one of those needs the session. A
  sign-in refused for the login or the key, or a security key prompt that
  was cancelled, is not tried again until the next connection. A sign-in
  that the network cut off is tried again once one of those needs the
  session.
- The app notices that the session ended within 5 seconds while it is new,
  and within 30 seconds after that. Whatever needs the session sooner waits
  for the next sign-in. What ran on a lost session goes on on the next: the
  chat reconnects and Server Status opens again. An upload on it ends with
  an error, and can be sent again.
- When a channel on that session does not open in time, the app checks the
  session, and signs in again if it is gone. With the keepalive turned off,
  that is how a session that a network dropped without a word is found.
- If the host's SSH key changed, or is not approved yet, the connection
  ends with that error, as it does without QUIC. This holds for the sign-in
  beside a reconnect over QUIC too. The app then forgets what the host said
  for reconnects, so the next connection signs in first and stops at the
  key as well.
- A reconnect with what the host said last time dials QUIC at once and signs
  in over SSH at the same time. If the sign-in is done and QUIC has not
  answered after its head start, the app asks over SSH again, as on a first
  connection. The head start is the desktop's: three round trips of the
  last connection and 50 ms, at least 1.2 seconds and at most 3 seconds. A
  host signed in to with a security key gets no such reconnect: it signs in
  first.
- When the phone's network changes, or the app comes back to the front, the
  app checks within 5 seconds that QUIC and the SSH session beside it still
  hear from the host. A session busy with an upload is given until about 30
  seconds after the upload last moved. A connection found gone that way
  does not count against QUIC, unless the host never answered on it. The
  15 seconds a connection must last to count as working include any time
  the phone slept.
- Each time the phone requests QUIC access over SSH it makes a fresh
  client key. Only a fast reconnect to that host reuses the key. This
  keeps separate hosts from seeing a shared client key. The phone keeps
  the key in memory with the host's reconnect details and discards them
  together. After the app is closed, its next connection asks over SSH again.

QUIC keeps a quiet connection alive with a packet every 10 seconds, because
some NATs forget a UDP flow after 30 seconds. SSH's keepalive is every 30
seconds by default. A phone that keeps its connection in the background
therefore wakes its radio more often over QUIC.

## Taking access away

Removing someone's SSH access does not end a QUIC connection that is open,
just as it does not end an open SSH session. Their desktop can also come
back without SSH for up to 24 hours after its last connection closed. While
connected, it has a terminal on the host, and from there it can let its key
in again, as it could add an SSH key. To cut every QUIC client off at once,
set `quic_server.enabled = false` on the host, or restart its mux server:
their connections close, and only SSH lets them back.

## Limits

- The phone apps keep a host behind a jump host on SSH, and a host reached
  through the app's own tailnet too unless its switch is on (see "On the
  phone").
- A host is listened for at the addresses SSH connections arrive at, at most
  8 of them, not at every address it has.
- A host reached at a link-local IPv6 address (`fe80::`) stays on SSH: its
  ThinkTerm offers no QUIC there. The desktop counts that as QUIC failing,
  so it asks again only as often as after any failure.
- A key agent that asks for approval by itself, with a fingerprint or a
  touch, looks to the desktop like keys alone. When a reconnect without SSH
  answers only after its head start, and after the sign-in beside it has
  reached the agent, the agent asks for approval that is then not needed.
- On Windows, another program running as the same user can take over the
  host's UDP port. It cannot complete a handshake, so the connection only
  goes back to SSH.
- The SSH connection a password-only host keeps beside QUIC can die without
  a sound, for one when the laptop moves to another network: QUIC moves with
  it, SSH does not. Unless a reverse access channel times out first, that is
  found out only once TCP gives up resending the keepalive, which takes
  about 15 minutes on Linux by default. With the `Ssh2` backend, which
  sends no keepalive, it is found out only when a reverse access channel
  times out.
