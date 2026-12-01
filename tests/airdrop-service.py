#!/usr/bin/python3
"""Exercise the actual radio service on a private bus with its fake backend."""
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import time
from gi.repository import Gio, GLib

binary = str(pathlib.Path(sys.argv[1]).resolve())
address = os.environ["DBUS_SESSION_BUS_ADDRESS"]
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
name = "org.blueman.AirDropRadio"
path = "/org/blueman/AirDropRadio"
interface = name + ".Radio1"


def call(destination, object_path, api, method, signature=None, args=()):
    return bus.call_sync(
        destination, object_path, api, method,
        GLib.Variant(signature, args) if signature else None,
        None, Gio.DBusCallFlags.NO_AUTO_START, 5000, None,
    ).unpack()


with tempfile.TemporaryDirectory(prefix="airdrop-service-") as directory:
    process = subprocess.Popen(
        [binary, "--bus", address, "--run-dir", directory + "/run",
         "--fake", directory + "/fake"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    try:
        for _ in range(100):
            if process.poll() is not None:
                raise AssertionError("Radio service exited during startup")
            if call("org.freedesktop.DBus", "/org/freedesktop/DBus",
                    "org.freedesktop.DBus", "NameHasOwner", "(s)", (name,))[0]:
                break
            time.sleep(.05)
        else:
            raise AssertionError("Radio service did not register")
        for method, signature, args in [
            ("Probe", None, ()),
            ("ProbeMode", "(s)", ("concurrent",)),
        ]:
            report = json.loads(call(name, path, interface, method, signature, args)[0])
            assert "station" in report, report
        lease, link = call(name, path, interface, "Acquire", "(u)", (0,))
        assert lease and link["interface"], link
        other = Gio.DBusConnection.new_for_address_sync(
            address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        other.call_sync(name, path, interface, "ShutdownIfIdle", None, None,
                        Gio.DBusCallFlags.NO_AUTO_START, 5000, None)
        time.sleep(.1)
        assert call(name, path, "org.freedesktop.DBus.Properties", "Get", "(ss)", (interface, "State"))[0] == "up"
        call(name, path, interface, "Release", "(t)", (lease,))
        state = call(name, path, "org.freedesktop.DBus.Properties",
                     "Get", "(ss)", (interface, "State"))[0]
        assert state == "idle", state
        other.call_sync(name, path, interface, "ShutdownIfIdle", None, None,
                        Gio.DBusCallFlags.NO_AUTO_START, 5000, None)
        process.wait(timeout=5)
        other.close_sync(None)
    finally:
        if process.poll() is None:
            process.terminate()
        output, error = process.communicate(timeout=10)
        assert process.returncode == 0 and "panicked" not in error, error
print("PASS: actual service Probe/ProbeMode, Acquire/Release and clean shutdown")
