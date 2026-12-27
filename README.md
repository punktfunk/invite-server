# punktfunk-invite-server

Punktfunk is self-hosted game streaming. With an invite, a friend can join a host that sits behind
a home router. This server is what makes that work: it tells the host and the friend's device each
other's public address, and they then connect to each other directly. No stream passes through it.

You only need this if you don't want to use Punktfunk's own instance.

## What it sees

| The server sees | The server never sees |
| --- | --- |
| The host's public address and port, while an invite is open | The stream, or any key |
| The friend's public address and port, each time they join or rejoin | The invite's secret |
| A random invite id, and the random token it is made from | Device names and fingerprints (sealed with a key from the secret) |
| When the invite opened and when a device joined | Whether a device was let in |
| | The host's fingerprint, an account, a game |

It keeps this in memory only and writes no address and no invite id to any log. A server that was
broken into could refuse service and learn which addresses met and when. It could not read or
change a stream, and could not admit anyone to a host.

## What it needs

- A public IPv4 address of its own, on the machine's network interface. Hosts and apps reach the
  server over IPv4 today. A public IPv6 address is optional; on a machine without one, start the
  server with `--no-ipv6`.
  When the machine has more than one address in a family, start the server with
  `--bind <address>` for the address your DNS name points to, because a reply that leaves from
  another address never arrives.
- **No router, proxy or load balancer in front of it.** The server has to see each sender's real
  address and port.
- In a container, **the host's network** (`--network host`). A bridged or rootless container hands
  the server its gateway's address in place of the sender's.
- **UDP port 9770** open for incoming packets in the machine's and the provider's firewall.
- A DNS name with an A record, to type into the host. Add an AAAA record only when the machine
  has a public IPv6 address too.

It needs no database, no disk and no configuration file.

## Run it

As a binary:

    cargo build --release --locked
    ./target/release/punktfunk-invite-server

On a machine with several IPv6 addresses (documentation addresses shown):

    ./target/release/punktfunk-invite-server --bind 203.0.113.10 --bind 2001:db8::10

As a container:

    docker build -t punktfunk-invite-server .
    docker run -d --restart unless-stopped --network host --read-only --cap-drop ALL \
        --name punktfunk-invite-server punktfunk-invite-server

Options: `--port <port>` (default 9770), `--bind <address>` (once per address family, default all
addresses), `--no-ipv4`, `--no-ipv6`. The container takes the same options after its image name.

In the Punktfunk console, choose to set up your own server when you first invite a friend, and
enter the DNS name. You can change it later under **Host → Network**.

## Update it

A server speaks one version of the invite protocol, and so do the hosts and apps that use it. When
the console or an app says that the server is too old, get the current source, then build and start
it again. Open invites carry on.

## What it logs

To standard error: the addresses it listens on, errors, and the stop. Every ten minutes, when they
changed, one line with the totals of packets received, sent and dropped. A socket error that
repeats is logged once in ten minutes. A restart forgets everything, and every host registers again
within 20 seconds.

## Sample privacy note

Adapt this to what your machine and provider do, and have it checked if the law asks that of you.

> **Invite server** — run by [name, contact address], hosted at [provider, country].
>
> When a host has an invite open, and when an invited device joins, this server receives their
> public IP addresses and ports, a random invite id, and data it can't read. It uses these only to
> connect the two. The legal basis is our legitimate interest in providing that connection
> (Art. 6(1)(f) GDPR).
>
> Everything is held in memory. A host's entry is deleted 60 seconds after its last message, a
> joining device's within 60 seconds after its last message, and the per-address rate limit within
> seconds. No address is written to a log. We can't identify you from what we keep, because we keep
> nothing.
>
> [If you block an abusive sender in a firewall: that address is stored for as long as the block.]
> [What your provider records about network traffic, and for how long.]

## License

MIT or Apache-2.0, at your choice.
