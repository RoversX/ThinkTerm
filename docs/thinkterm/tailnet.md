# The built-in tailnet

ThinkTerm can join a tailnet by itself, Tailscale's or a Headscale server's,
without the Tailscale app: `thinkterm tailnet up`, or the Tailscale group in
Remote Hosts. It runs in `thinkterm-tailnet`, the background program that also
holds the [WireGuard tunnels](wireguard.md), as your user, without
administrator rights. This page says what it keeps, what it lets in, and where
it differs from Tailscale's own client.

## What it keeps

The node's keys, and an auth key if you gave one, are in `tailnet.json` beside
the SSH host catalog, encrypted. Only you can open that folder and its files. An auth key is read from standard input
(`thinkterm tailnet up --auth-key-stdin < FILE`), never from the command line,
where other programs and your shell's history would see it. The phone apps keep
theirs in the system keychain.

The control server is reached over HTTPS only, and a sign-in link it sends is
opened only if it is a web page.

## What it lets in

Nothing, unless you ask:

- `thinkterm tailnet up --serve-ssh` lets machines of the tailnet reach this
  machine's SSH server, port 22;
- `thinkterm tailnet serve add PORT` lets them reach another port.

The tailnet's access rules decide which machines may. What listens on the port
sees each connection come from 127.0.0.1 or ::1, so it applies its rules for
local connections: keep its own password or keys on.

Ports opened with `serve add` close when the node joins another tailnet or
becomes another node. SSH opened with `--serve-ssh` stays open, as with
Tailscale's `tailscale up --ssh`: signed in to another tailnet, that tailnet's
rules decide who reaches it.

OpenSSH 9.8 and later penalize an address that keeps failing to sign in
(`PerSourcePenalties`). As every connection from the tailnet comes from
127.0.0.1, one machine's failures can lock all of them out. If you serve SSH to
the tailnet, check that the loopback addresses are exempt, with
`PerSourcePenaltyExemptList 127.0.0.1,::1` in `sshd_config`.

The answers to the node's own connections come in whatever the access rules
say, as with Tailscale's client: the rules are for connections made to it.

## Forward a local port to a tailnet device

Open **Remote Hosts → Tailscale settings → Local port forwarding**. Choose a
device, enter its service port and a local port, then select **Save and start**.
The CLI manages the same rules. For a model API on port 8000 of a device called
`model-box`, run:

```sh
thinkterm tailnet forward add 18000 model-box 8000
thinkterm tailnet forward list
```

Local programs can now use `http://127.0.0.1:18000`. The service must listen
on its tailnet address and allow ThinkTerm's node to connect. Any program on
this laptop can connect to the loopback port, so keep the service's own
authentication enabled.

Use `forward stop 18000` or `forward start 18000` to change a saved rule,
and `forward remove 18000` to delete it. Closing a desktop window leaves the
listener running. After a full background shutdown, rules start stopped
unless **Restore enabled rules on startup** is on. Set this preference with
`thinkterm tailnet forward restore on` or `off`. Turning the tailnet off or
logging out stops the rules and keeps their definitions. If the local port is
already in use, the rule is saved in the stopped state. Free the port and
start the rule when ready.

## Its log

`thinkterm-tailnet` writes `thinkterm-tailnet-log-PID.txt` in the folder of
the mux server's log. Normally it keeps ThinkTerm's own messages only. The
libraries it uses are not heard: Tailscale's records name peers' public
addresses and the control server.

To look into a problem, set `THINKTERM_TAILNET_LOG` where the mux server
starts, which passes it on, in the form of `WEZTERM_LOG`: `debug` for
everything, or `warn,thinkterm=info,ts_control=debug` to look into one
library. The libraries' records then come too, addresses and all, up to
`debug`: their `trace` records carry the control server's whole answers. The
sign-in link is left out even then, as whoever opens it may take the machine
into their own tailnet. The log grows fast: at `info`, by several times the
data that goes through the tailnet, and by kilobytes a second while nothing
goes. While it is set, when the system refuses to send the tailnet's UDP, as
a firewall may, the error is logged the first time, then at most once a
minute for each kind of error, with the number not logged since.

## On a phone, through the Tailscale app

By default, while the app's own tailnet is on, a phone reaches the tailnet's
machines through the app's own node. To use the Tailscale app for them
instead, turn on **Connect through the Tailscale app** in the app's Tailscale
settings. The tailnet's addresses and names then go over the phone's own
network, which the Tailscale app carries, exactly as with the app's own
tailnet off: names are looked up by the phone's resolver, which is the
network's DNS server while the Tailscale app is off, and a host with a jump
host goes through it. The app stays signed in to the tailnet, so its machine
list still works.

The switch is off by default and shown only while the app's own tailnet is on.
It applies to new connections; open ones stay as they were made. When a
machine it sent over the phone's network cannot be reached, the error says
that it went through the Tailscale app, and the app suggests checking that the
Tailscale app is on and connected. The app does not check that itself.

## Where it differs from Tailscale's client

- **Tailnet Lock.** The node does not check the signatures Tailnet Lock puts on
  node keys. The SSH host key of each machine is still checked.
- **Names.** On a phone, while the app's own tailnet is on and **Connect
  through the Tailscale app** is off, a name under `ts.net` or the tailnet's
  own domain that its node does not know, or cannot be asked because it is
  not running, is not looked up on the network's DNS server, which would learn
  the tailnet's name from it. That includes another tailnet's names that the
  Tailscale app would resolve: reach those machines by their 100.x address
  while the app's own tailnet is on, or turn on **Connect through the
  Tailscale app**.
