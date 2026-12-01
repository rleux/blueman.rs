#!/usr/bin/python3
"""Record BlueZ BLE discovery metadata; never pair, connect, or change power."""
import argparse
import collections
import datetime
import json
import signal
import sys
import time

from gi.repository import Gio, GLib

ADAPTER = "org.bluez.Adapter1"
DEVICE = "org.bluez.Device1"


def emit(event, **fields):
    print(json.dumps({"time": datetime.datetime.now().astimezone().isoformat(timespec="milliseconds"),
                      "event": event, **fields}), flush=True)


def apple_tlvs(data):
    """Decode TLV headers and AirDrop version; omit tags and contact hashes."""
    if len(data) > 255:
        return {"malformed": "manufacturer data exceeds 255 bytes"}
    types, airdrop, offset = [], [], 0
    while offset < len(data):
        if len(data) - offset < 2:
            return {"types": types, "airdrop": airdrop, "malformed": "truncated TLV header"}
        kind, size = data[offset:offset + 2]
        offset += 2
        if offset + size > len(data):
            return {"types": types, "airdrop": airdrop, "malformed": "truncated TLV payload"}
        types.append({"type": f"0x{kind:02x}", "length": size})
        if kind == 5:
            item = {"length": size}
            if size == 18:
                item.update(version=data[offset + 8],
                            contact_hashes_present=any(data[offset + 9:offset + 17]))
            airdrop.append(item)
        offset += size
    return {"types": types, "airdrop": airdrop}


class Capture:
    def __init__(self, bus):
        self.bus = bus
        self.owner = None
        self.adapter = None
        self.started = False
        self.subscriptions = []
        self.recent = collections.OrderedDict()
        self.counts = dict(manufacturer_reports=0, apple_reports=0, airdrop_reports=0)

    def call(self, destination, path, interface, method, arguments=None):
        return self.bus.call_sync(destination, path, interface, method, arguments, None,
                                  Gio.DBusCallFlags.NONE, 5000, None).unpack()

    def observe(self, path, properties, cached=False):
        if not self.adapter or not path.startswith(self.adapter + "/dev_"):
            return
        manufacturer = properties.get("ManufacturerData")
        if manufacturer is None:
            return
        if not cached:
            self.counts["manufacturer_reports"] += 1
        if 0x004c not in manufacturer:
            return
        data = bytes(manufacturer[0x004c])
        decoded = apple_tlvs(data)
        if not cached:
            self.counts["apple_reports"] += 1
            self.counts["airdrop_reports"] += bool(decoded.get("airdrop"))
        now = time.monotonic()
        previous = self.recent.pop(path, None)
        if previous and previous[0] == data and previous[1] == cached and now - previous[2] < 1:
            self.recent[path] = previous
            return
        self.recent[path] = (data, cached, now)
        if len(self.recent) > 256:
            self.recent.popitem(last=False)
        emit("apple_advertisement", device=path.rsplit("/", 1)[-1], cached=cached,
             rssi=properties.get("RSSI"), **decoded)

    def start(self):
        self.owner = self.call("org.freedesktop.DBus", "/org/freedesktop/DBus",
                               "org.freedesktop.DBus", "GetNameOwner",
                               GLib.Variant("(s)", ("org.bluez",)))[0]
        self.subscriptions.append(self.bus.signal_subscribe(
            self.owner, "org.freedesktop.DBus.ObjectManager", "InterfacesAdded", "/", None,
            Gio.DBusSignalFlags.NONE, self.added))
        self.subscriptions.append(self.bus.signal_subscribe(
            self.owner, "org.freedesktop.DBus.Properties", "PropertiesChanged", None, None,
            Gio.DBusSignalFlags.NONE, self.changed))
        objects = self.call(self.owner, "/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects")[0]
        self.adapter = next((path for path in sorted(objects)
                             if objects[path].get(ADAPTER, {}).get("Powered")), None)
        if self.adapter is None:
            raise RuntimeError("No powered Bluetooth adapter; BLE logging did not start")
        emit("adapter", path=self.adapter, powered=True, bluez_owner=self.owner)
        for path, interfaces in objects.items():
            if DEVICE in interfaces:
                self.observe(path, interfaces[DEVICE], cached=True)
        filters = {"Transport": GLib.Variant("s", "le"),
                   "DuplicateData": GLib.Variant("b", True), "Pattern": GLib.Variant("s", "")}
        self.call(self.owner, self.adapter, ADAPTER, "SetDiscoveryFilter",
                  GLib.Variant("(a{sv})", (filters,)))
        self.call(self.owner, self.adapter, ADAPTER, "StartDiscovery")
        self.started = True
        emit("scan_started", adapter=self.adapter, transport="le")

    def added(self, connection, sender, path, interface, member, args):
        device, interfaces = args.unpack()
        if DEVICE in interfaces:
            self.observe(device, interfaces[DEVICE])

    def changed(self, connection, sender, path, interface, member, args):
        changed_interface, properties, invalidated = args.unpack()
        if changed_interface == DEVICE:
            self.observe(path, properties)
        elif path == self.adapter and changed_interface == ADAPTER:
            emit("adapter_changed", **{key: properties[key] for key in ("Powered", "Discovering")
                                        if key in properties})

    def heartbeat(self):
        emit("heartbeat", **self.counts)
        return GLib.SOURCE_CONTINUE

    def stop(self):
        if self.started:
            try:
                # Releases only this process's discovery session, not other applications'.
                self.call(self.owner, self.adapter, ADAPTER, "StopDiscovery")
            except GLib.Error as error:
                emit("cleanup_error", message=str(error))
            self.started = False
        for subscription in self.subscriptions:
            self.bus.signal_unsubscribe(subscription)
        self.subscriptions.clear()
        emit("scan_stopped", **self.counts)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=360)
    args = parser.parse_args()
    if not 1 <= args.seconds <= 3900:
        parser.error("seconds must be 1..3900")
    capture = None
    try:
        capture = Capture(Gio.bus_get_sync(Gio.BusType.SYSTEM, None))
        loop = GLib.MainLoop()

        def finish():
            loop.quit()
            return GLib.SOURCE_REMOVE

        for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, number, finish)
        GLib.timeout_add_seconds(args.seconds, finish)
        GLib.timeout_add_seconds(5, capture.heartbeat)
        capture.start()
        loop.run()
        return 0
    except (GLib.Error, RuntimeError) as error:
        emit("error", message=str(error))
        print(str(error), file=sys.stderr)
        return 1
    finally:
        if capture is not None:
            capture.stop()


if __name__ == "__main__":
    sys.exit(main())
