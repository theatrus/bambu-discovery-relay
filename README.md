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
```

For example, printers on `iot0` with fixed addresses, slicers on `lan0`:

```
bambu-discovery-relay --listen iot0 --forward lan0 \
    --allow 192.0.2.10 --allow 192.0.2.11
```

It logs each printer when it first appears and when its address or name
changes, and each kind of rejected packet once per source.

## Running it

`contrib/bambu-discovery-relay.service` is a systemd unit that runs the relay
as a dynamic user with no capabilities and most of systemd's sandboxing
switched on. Edit `ExecStart` for your interfaces, then:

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
- It relays only the printers' own announcements. It does not answer
  searches or change packets in any way.
- Linux only, since it binds sockets to interfaces.

## License

Apache License 2.0. See [LICENSE](LICENSE).
