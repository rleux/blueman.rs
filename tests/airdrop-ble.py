#!/usr/bin/python3
"""BLE logger tests with fake D-Bus calls; no real discovery is started."""
import contextlib
import importlib.util
import io
import json
import pathlib
import unittest
from unittest.mock import patch

from gi.repository import GLib

source = pathlib.Path(__file__).resolve().parent.parent / "tools/log-airdrop-ble.py"
spec = importlib.util.spec_from_file_location("ble_logger", source)
ble = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ble)
ADAPTER = "/org/bluez/hci0"
PHONE = ADAPTER + "/dev_01_02_03_04_05_06"
DATA = bytes([5, 18, 0x40, 1, 2, 3, 0, 0, 0, 0, 3]) + bytes(range(1, 9)) + b"\x00"


class Reply:
    def __init__(self, value):
        self.value = value

    def unpack(self):
        return self.value


class Bus:
    def __init__(self, powered=True, fail_start=False):
        self.powered, self.fail_start = powered, fail_start
        self.calls, self.subscriptions, self.removed = [], [], []

    def call_sync(self, destination, path, interface, method, arguments, *rest):
        self.calls.append((destination, method, arguments))
        if method == "GetNameOwner":
            return Reply((":1.42",))
        if method == "GetManagedObjects":
            return Reply(({ADAPTER: {ble.ADAPTER: {"Powered": self.powered}},
                           PHONE: {ble.DEVICE: {"ManufacturerData": {0x004c: DATA}}}},))
        if method == "StartDiscovery" and self.fail_start:
            raise GLib.Error("test discovery failure")
        return Reply(())

    def signal_subscribe(self, *args):
        self.subscriptions.append(args)
        return len(self.subscriptions)

    def signal_unsubscribe(self, subscription):
        self.removed.append(subscription)


class Tests(unittest.TestCase):
    def test_tlvs_decode_airdrop_without_recording_contact_values(self):
        decoded = ble.apple_tlvs(DATA)
        self.assertEqual(decoded["airdrop"], [{"length": 18, "version": 3, "contact_hashes_present": True}])
        self.assertEqual(decoded["types"], [{"type": "0x05", "length": 18}])
        self.assertNotIn("payload", decoded)
        self.assertNotIn("tag", decoded)
        self.assertFalse(ble.apple_tlvs(DATA[:11] + bytes(9))["airdrop"][0]["contact_hashes_present"])
        for data in [b"\x05", DATA[:-1], bytes(256)]:
            self.assertIn("malformed", ble.apple_tlvs(data))
        self.assertEqual(ble.apple_tlvs(b"\x10\x01\xff" + DATA)["types"][1]["type"], "0x05")

    def test_owned_scan_cache_labels_live_events_and_cleanup(self):
        bus, output = Bus(), io.StringIO()
        capture = ble.Capture(bus)
        with contextlib.redirect_stdout(output):
            capture.start()
            self.assertEqual(capture.counts["apple_reports"], 0)
            properties = {"ManufacturerData": GLib.Variant("a{qv}", {0x004c: GLib.Variant("ay", DATA)}),
                          "RSSI": GLib.Variant("n", -42)}
            changed = GLib.Variant("(sa{sv}as)", (ble.DEVICE, properties, []))
            for _ in range(2):
                capture.changed(None, ":1.42", PHONE, None, None, changed)
            capture.observe("/org/bluez/hci1/dev_other", {"ManufacturerData": {0x004c: DATA}})
            capture.stop()
        events = [json.loads(line) for line in output.getvalue().splitlines()]
        adverts = [event for event in events if event["event"] == "apple_advertisement"]
        self.assertEqual([event["cached"] for event in adverts], [True, False])
        self.assertEqual(adverts[1]["rssi"], -42)
        self.assertEqual(events[-1]["airdrop_reports"], 2)
        self.assertEqual([method for _, method, _ in bus.calls],
                         ["GetNameOwner", "GetManagedObjects", "SetDiscoveryFilter", "StartDiscovery", "StopDiscovery"])
        self.assertTrue(all(owner == ":1.42" for owner, _, _ in bus.calls[1:]))
        self.assertEqual(bus.calls[2][2].unpack()[0], {"Transport": "le", "DuplicateData": True, "Pattern": ""})
        self.assertEqual(len(bus.removed), len(bus.subscriptions))

    def test_power_off_and_failed_start_never_stop_someone_elses_discovery(self):
        for bus, error in [(Bus(powered=False), RuntimeError), (Bus(fail_start=True), GLib.Error)]:
            with patch.object(ble, "emit"):
                capture = ble.Capture(bus)
                with self.assertRaises(error):
                    capture.start()
                capture.stop()
            self.assertNotIn("StopDiscovery", [method for _, method, _ in bus.calls])

    def test_device_history_is_bounded(self):
        capture = ble.Capture(Bus())
        capture.adapter = ADAPTER
        with patch.object(ble, "emit"):
            for index in range(400):
                capture.observe(ADAPTER + f"/dev_{index}", {"ManufacturerData": {0x004c: DATA}})
        self.assertEqual(len(capture.recent), 256)


if __name__ == "__main__":
    unittest.main()
