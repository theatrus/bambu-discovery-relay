# bambu-discovery-relay

Bambu Lab printers announce themselves with a broadcast to UDP port 2021
every few seconds, and Bambu Studio, OrcaSlicer and the Bambu Handy app find
printers only by listening for it. A broadcast stays on its own network, so
once the printers move to an IoT VLAN the slicers on your main network stop
seeing them, even when routing between the two works.

`bambu-discovery-relay` runs on the router (or any host with a leg on both
networks). It listens for the announcements on one interface and broadcasts
them again on one or more others. It is a single static binary with one
dependency ([`socket2`](https://crates.io/crates/socket2)), needs no
privileges, and relays in one direction only.

It can also relay **searches** the other way, for devices that are found by
question and answer rather than by announcement (newer xTool machines, and
eufyMake and other devices that use the "PPPP" peer-to-peer library). See
[Relaying searches](#relaying-searches); that part needs `CAP_NET_RAW`.

## What it relays

An announcement looks like this:

```
NOTIFY * HTTP/1.1
Location: 192.0.2.10
NT: urn:bambulab-com:device:3dprinter:1
USN: 00M00A000000001
DevModel.bambu.com: BL-P001
DevName.bambu.com: Workshop X1
...
```

The slicer connects to the address in `Location`, not to the packet's source,
so the relayed copy still points at the printer. That is also why the relay
checks each packet before passing it on:

- it must be a `NOTIFY` with `NT: urn:bambulab-com:device:3dprinter:1`;
- `Location` must be the sender's own IPv4 address, so a device on the IoT
  network cannot point your slicers at some other host;
- the sender must be in `--allow`, if you give it;
- each source may send one packet a second, in bursts of up to five (a
  printer sends about one every five seconds);
- packets over 2048 bytes are dropped.

Nothing goes from the forward interfaces back to the listening one.

## Usage

```
bambu-discovery-relay --listen <IFACE> --forward <IFACE> [options]

  --listen <IFACE>    Interface the printers are on (required)
  --forward <IFACE>   Interface to rebroadcast on; repeat for more than one
  --allow <CIDR>      Only relay announcements from these IPv4 sources;
                      repeat for more than one (default: any source)
  --port <PORT>       Discovery port (default: 2021)
  --verbose           Log every packet relayed or dropped

Search relay (needs CAP_NET_RAW):
  --search <PORT>[@<GROUP>]
                      Copy searches sent to UDP PORT on a --forward interface
                      (as broadcasts, or to multicast GROUP) to each --device,
                      keeping the sender's address; repeat for more than one
  --device <IPv4>     A device on the --listen network to copy searches to;
                      repeat for more than one (required with --search)
```

For example, printers on `iot0` with fixed addresses, slicers on `lan0`:

```
bambu-discovery-relay --listen iot0 --forward lan0 \
    --allow 192.0.2.10 --allow 192.0.2.11
```

It logs each printer when it first appears and when its address or name
changes, and each kind of rejected packet once per source.

## Relaying searches

Some devices never announce themselves. The app sends a search to a
broadcast or multicast address, and each device that hears it answers the
sender directly. With `--search`, the relay listens for these searches on
the `--forward` interfaces and sends a copy of each, by unicast, to every
`--device` on the `--listen` network. The copy keeps the app's own address
and port as its source, so the device answers the app, through the router,
just as it would on one network. Answering on the device's behalf would not
do: some apps take the device's address from where the answer came from.

Searches tested so far:

| Devices | Option | How the device answers |
|---|---|---|
| xTool machines on newer firmware (WebSocket on TCP 28900) | `--search 25353@239.0.1.251` | encrypted JSON, from UDP 25353 |
| eufyMake, and other devices using the PPPP library | `--search 32108` | `PunchPkt`, from a random UDP port |

xTool Creative Space sends the same search to several multicast groups; the
relay needs to hear only one of them. Older xTool machines take a plain JSON
search on UDP 20000 that names the address to answer (`--search 20000`,
untested).

Every search goes to every device. A device ignores searches meant for
other kinds, so one list will do, and you can run a second copy of the relay
(with `--port` set to an unused port) if you would rather keep them apart.

Checks on each search: the sender must be a unicast address and not one of
the devices, the payload at most 1472 bytes, and each sender is limited to
four searches a second, in bursts of up to sixteen.

What else it needs:

- **`CAP_NET_RAW`**, to send with the app's address. In the systemd unit,
  set `CapabilityBoundingSet=CAP_NET_RAW` and `AmbientCapabilities=CAP_NET_RAW`.
- **The firewall must let the searches reach the relay**: UDP to each
  search port, arriving on the forward interfaces (multicast, for a
  `PORT@GROUP` search).
- **The firewall must let the answers through** from the devices to the
  client network. The copy leaves the router, so connection tracking takes
  an answer from the same port (xTool's) as a reply. An answer from another
  port (PPPP's) is a new flow and needs its own rule, for example UDP from
  the device's address to the client network.

## Installing

Each [release](https://github.com/theatrus/bambu-discovery-relay/releases)
has static binaries for x86_64 and arm64 Linux, as `.deb`, `.rpm` and
`.tar.gz`, with a `SHA256SUMS` file. The packages are not signed with GPG,
but every file has a build attestation, which the GitHub CLI checks:

```
gh attestation verify <file> --repo theatrus/bambu-discovery-relay
```

### deb and rpm

```
sudo apt install ./bambu-discovery-relay_*_amd64.deb     # Debian, Ubuntu
sudo dnf install ./bambu-discovery-relay-*.x86_64.rpm    # Fedora, RHEL
```

Set your interfaces in `/etc/bambu-discovery-relay.conf`, then start it
(installing the package does not):

```
sudo systemctl enable --now bambu-discovery-relay
```

The service runs as a dynamic user with no capabilities and most of
systemd's sandboxing switched on. `--search` needs one capability; add it
with `sudo systemctl edit bambu-discovery-relay`:

```
[Service]
CapabilityBoundingSet=CAP_NET_RAW
AmbientCapabilities=CAP_NET_RAW
```

### Docker

The container must use the host's network, since it binds to the host's
interfaces:

```
docker run -d --name bambu-discovery-relay --restart unless-stopped \
    --network host --cap-drop ALL --read-only \
    ghcr.io/theatrus/bambu-discovery-relay:latest \
    --listen iot0 --forward lan0
```

It runs as an unprivileged user. For `--search`, add
`--user 0 --cap-add NET_RAW`, because Docker gives added capabilities only
to root. This needs Docker on Linux itself; Docker Desktop's host network is
a virtual machine's.

### From source

`contrib/bambu-discovery-relay.service` is the same unit with the options in
`ExecStart`. Edit it for your interfaces, then:

```
cargo build --release
sudo install -m 0755 target/release/bambu-discovery-relay /usr/local/bin/
sudo install -m 0644 contrib/bambu-discovery-relay.service /etc/systemd/system/
sudo systemctl enable --now bambu-discovery-relay
```

Binding a socket to an interface (`SO_BINDTODEVICE`) needs no privilege on
Linux 5.7 and later. The relay exits if an interface is deleted and created
again (a VLAN brought down and up, say), because its socket would no longer
hear anything; the unit's `Restart=always` brings it back on the new one.

## What else you need

- **Your firewall must let the announcements reach the relay**: UDP to port
  2021 from the printers, arriving on the listening interface. Many IoT
  setups drop broadcasts to the router; add the accept above that drop.
- **The slicer must reach the printers.** Discovery only tells it where they
  are. It then connects to the printer on TCP 8883 (MQTT over TLS), 990
  (FTPS, for sending jobs) and 322 or 6000 (the camera, by model).
- **LAN-only mode.** A printer cut off from the internet must be in LAN-only
  mode, and the slicer then asks for its access code, shown on the printer's
  screen.

## Limits

- IPv4 only; the printers announce over IPv4.
- It does not change announcements or searches, and does not answer
  searches itself.
- Searches go to the devices you name, not to a broadcast on the device
  network, so a new device must be added with `--device`.
- Linux only, since it binds sockets to interfaces.

## License

Apache License 2.0. See [LICENSE](LICENSE).
