# WireGuard tunnels

ThinkTerm can reach SSH hosts through a WireGuard tunnel of its own, made
from a standard WireGuard configuration (a `wg-quick` `.conf` file). The
tunnel runs inside ThinkTerm, in user space, and carries ThinkTerm's own
connections to the hosts that select it. It is not a system VPN: no other
program on the computer goes through it, nothing is routed for the system,
and no administrator rights are needed.

It sits beside the built-in tailnet. The tailnet finds its machines through
a control server and gets through NAT on its own; a WireGuard tunnel goes
straight to a server you already run, with nothing in between.

This is for the desktop app and `thinkterm` on macOS, Linux and Windows. The
phone apps do not have it yet.

## Importing a tunnel

In the app, open **Remote Hosts**. The **WireGuard** group lists the
tunnels; **Import…** picks a `.conf` file and keeps it as a tunnel named
after the file, turned on.

From the command line:

```console
$ thinkterm wireguard import ~/Downloads/home.conf
Kept home. Its public key, for the server: 3xFp…=
$ thinkterm wireguard list
home  vpn.example.com:51820         up
```

`--name` chooses another name, `--replace` replaces a tunnel of the same
name, and `--off` keeps it off until `thinkterm wireguard up home`. A file
on standard input is read with `import - --name home`. Names that differ only
in case (`Home`, `home`) are one name to the files macOS and Windows keep, so a
second one is refused (the app names it `home-2` instead), and a name does not
end in `.`, which Windows leaves out of file names.

The server has to know the tunnel's public key as one of its peers. If the
configuration came from the server, it already does. To make one yourself:

```console
$ thinkterm wireguard genkey --output home.key
Wrote the pair to home.key.
PublicKey  = …
```

The pair goes into a new file only you can read (or into a pipe); the private
key is not shown on the screen. Put the private key in your `.conf`'s
`[Interface]` and give the public key to the server.

## Putting a host on it

In a host's form in Remote Hosts, choose **WireGuard** as its **Network**;
the tunnels appear under it, and the lit one is the host's. The host's
address is then an address inside the tunnel, as its server's `AllowedIPs`
carry it: `192.0.2.5`, or a name the system resolves to such an address.

In `~/.ssh/config`, or an `ssh_domains` entry's `ssh_option`, the same is
two options. A host from `~/.ssh/config` keeps them in Remote Hosts too. A
host saved in Remote Hosts goes by the network its form picks, the system's
included, whatever `~/.ssh/config` says; its form does not take these two
options.

```
IgnoreUnknown thinkterm_*

Host lab
    HostName 192.0.2.5
    thinkterm_network wireguard
    thinkterm_wireguard home
```

Place `IgnoreUnknown` before the first `Host` block in a shared SSH config.
OpenSSH then ignores the ThinkTerm options and uses its own network settings.
ThinkTerm uses the selected tunnel.

A host on a tunnel goes through that tunnel and nothing else. When the
tunnel is off, missing, or does not carry the host's address, the connection
fails and says why; it never falls back to the system network. For the same
reason a host on a tunnel cannot use Mosh, a jump host, `ProxyCommand` or
`BindAddress`. A host in `~/.ssh/config` whose network ThinkTerm cannot follow
(a misspelled `thinkterm_network`, `wireguard` with no tunnel named) is not
opened, and is not copied into Remote Hosts until a network is picked there.

A connection holds to the tunnel's configuration as it was when the
connection was set up: if the tunnel is imported again with `--replace`
meanwhile, the connection is refused rather than carried to the new server.
Connecting again goes through the new configuration, but a host's saved
password is not sent through it: it is asked for instead, until you save the
host again or start ThinkTerm again.

The keys of hosts reached through a tunnel are kept in a file of the
tunnel's own, `~/.ssh/known_hosts.wireguard-NAME`, unless the host's
configuration names a `UserKnownHostsFile`: two tunnels can each reach a
different machine at the same private address.

## Seeing how it is doing

The tunnel's card in Remote Hosts shows whether its server answers; one
that leaves a handshake unanswered for 15 s shows as not answering, and
its server's name is looked up again if it has not been for a minute, so a
server whose dynamic DNS address changed is found again by itself.
`thinkterm wireguard up home` asks it again with a new handshake, and exits
with an error when the server did not answer, or when nothing took the
tunnel up (no mux server running); the tunnel stays on either way. Its
panel shows the last handshake, the traffic both ways, its public key with
a button to copy it, and the switch that turns it on and off.

```console
$ thinkterm wireguard status home
Tunnel:      home
State:       up
Public key:  3xFp…=
Addresses:   192.0.2.2/32
Server:      vpn.example.com:51820
  Carries:   192.0.2.0/24
  At:        203.0.113.7:51820
  Handshake: 12s ago
  Traffic:   1.2 MiB received, 340.0 KiB sent
```

`thinkterm wireguard down home` turns it off and `remove home` forgets it.
`export home` prints its configuration without its private key and
preshared keys; `export home --secrets --output home.conf` writes it whole
to a new file only you can read. The secrets are never printed onto the
screen, where they would stay in the scrollback, a screen share or a
recording; `--secrets` alone works only into a pipe or a file. On Windows,
where a new file takes the permissions of its folder, the file is written
only inside your own user folder.

The log of `thinkterm-tailnet` names a tunnel's servers by their place in
its configuration ("server 1"), never by their address or name.

## What a configuration may contain

| In the file | Here |
| --- | --- |
| `PrivateKey`, `Address` | Required. Connections use the first IPv4 or IPv6 interface address for their address family. A private key of all zeros, and a multicast, broadcast or unspecified address, are refused. |
| `MTU` | Used; 1280 when not set. |
| `PublicKey`, `Endpoint`, `AllowedIPs`, `PresharedKey`, `PersistentKeepalive` | Used. Each `[Peer]` needs an `Endpoint` and `AllowedIPs`. A `PersistentKeepalive` of 0, however written, is off, as `off` is. |
| `DNS` | Not used: hosts are reached by address, or by names the system resolves. |
| `ListenPort` | Not used: the tunnel sends from a port of its own choosing. |
| `PreUp`, `PostUp`, `PreDown`, `PostDown` | Never run. |
| `Table`, `FwMark`, `SaveConfig` | Not used. |
| Fields of modified protocols (AmneziaWG's `Jc`, `S1`, `H1`, …) | Refused: a standard tunnel cannot speak them. |

A configuration that lists the same server key twice, or the tunnel's own
key as a server's, is refused too.

## Limits

- The server has to be reachable directly over UDP: a public address, or a
  forwarded port. Nothing gets through NAT for it, and there is no relay.
- A network that blocks UDP, or WireGuard, blocks the tunnel.
- One configuration works on one device at a time. WireGuard knows a peer by
  its key, so a second device on the same configuration -- the official
  WireGuard app on the same computer included -- takes the tunnel from the
  first.
- A tunnel whose `AllowedIPs` is everything (`0.0.0.0/0`, `::/0`) still only
  carries the hosts that select it.

## Where it runs, and where it is kept

The tunnels run in `thinkterm-tailnet`, the background program that also
holds the built-in tailnet's node. ThinkTerm's mux server keeps it running
while the tailnet or any tunnel is on; the app and `thinkterm` ask it for
their connections over a socket only your user can open.

The tunnels are kept in `wireguard.json` beside the SSH host catalog, their
private and preshared keys encrypted. The file is never synced to other
devices.

---

WireGuard is a registered trademark of Jason A. Donenfeld.
