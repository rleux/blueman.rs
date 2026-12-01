#!/usr/bin/python3
"""Isolated applet integration test; run under dbus-run-session and xvfb-run."""
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from gi.repository import Gio, GLib

os.environ.update(DBUS_SYSTEM_BUS_ADDRESS=os.environ["DBUS_SESSION_BUS_ADDRESS"],
                  GSETTINGS_BACKEND="memory", GIO_USE_VFS="local", NO_AT_BRIDGE="1")
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
loop = GLib.MainLoop()
ADAPTER = "/org/bluez/hci0"
DEVICE = ADAPTER + "/dev_01_23_45_67_89_AB"
NAME = "org.blueman.Applet"
PATH = "/org/blueman/Applet"
OBEX_SESSION = "/org/bluez/obex/session0"
OBEX_TRANSFER = OBEX_SESSION + "/transfer0"
NM = "org.freedesktop.NetworkManager"
NM_PATH = "/org/freedesktop/NetworkManager"
NM_DEVICE = NM_PATH + "/Devices/1"
NM_ACTIVE = NM_PATH + "/ActiveConnection/1"
calls = []
agent = []
obex_agent = []
registered = threading.Event()
obex_registered = threading.Event()
failures = []
root = tempfile.TemporaryDirectory(prefix="blueman-rs-test-")
root_path = pathlib.Path(root.name)
shared = root_path / "shared"
shared.mkdir()
shutil.copy("/usr/share/glib-2.0/schemas/org.blueman.gschema.xml", root_path)
(root_path / "99-test.gschema.override").write_text(
    f"[org.blueman.transfer]\nopp-accept=true\nshared-path='{shared}'\n")
subprocess.run(["glib-compile-schemas", root.name], check=True)
os.environ["GSETTINGS_SCHEMA_DIR"] = root.name


def v(signature, value):
    return GLib.Variant(signature, value)


objects = {
    ADAPTER: {"org.bluez.Adapter1": {"Address": v("s", "AA:BB:CC:DD:EE:FF"),
        "Powered": v("b", True), "Discoverable": v("b", False), "DiscoverableTimeout": v("u", 0)}},
    DEVICE: {"org.bluez.Device1": {"Address": v("s", "01:23:45:67:89:AB"),
        "Alias": v("s", "Test mouse"), "Icon": v("s", "input-mouse"),
        "Connected": v("b", True), "Trusted": v("b", True), "Class": v("u", 0x580), "Adapter": v("o", ADAPTER)},
        "org.bluez.Battery1": {"Percentage": v("y", 75)}},
    OBEX_SESSION: {"org.bluez.obex.Session1": {"Destination": v("s", "01:23:45:67:89:AB"),
        "Source": v("s", "AA:BB:CC:DD:EE:FF"), "Root": v("s", root.name)}},
    OBEX_TRANSFER: {"org.bluez.obex.Transfer1": {"Name": v("s", "test.txt"), "Session": v("o", OBEX_SESSION),
        "Status": v("s", "queued"), "Size": v("t", 4)}},
    NM_DEVICE: {"org.freedesktop.NetworkManager.Device": {"ActiveConnection": v("o", NM_ACTIVE)}},
    NM_ACTIVE: {"org.freedesktop.NetworkManager.Connection.Active": {"State": v("u", 2)}},

}


def call(dest, path, interface, method, signature=None, args=(), connection=bus):
    return connection.call_sync(dest, path, interface, method,
        v(signature, args) if signature else None, None, Gio.DBusCallFlags.NONE, 5000, None).unpack()


def method(connection, sender, path, interface, member, parameters, invocation):
    args = parameters.unpack()
    calls.append((member, args))
    if member == "GetManagedObjects":
        result = v("(a{oa{sa{sv}}})", ({path: interfaces for path, interfaces in objects.items() if path.startswith("/org/bluez/hci")},))
    elif member == "RegisterAgent":
        (obex_agent if "obex" in interface else agent)[:] = [sender, args[0]]
        (obex_registered if "obex" in interface else registered).set()
        result = v("()", ())
    elif member == "Notify":
        result = v("(u)", (1,))
    elif member == "GetDeviceByIpIface":
        result = v("(o)", (NM_DEVICE,))
    elif member == "ListConnections":
        result = v("(ao)", ([],))
    elif member == "AddConnection":
        result = v("(o)", (NM_PATH + "/Settings/1",))
    elif member == "ActivateConnection":
        result = v("(o)", (NM_ACTIVE,))
    else:
        result = v("()", ())
    invocation.return_value(result)


def prop_get(connection, sender, path, interface, prop):
    return objects[path][interface][prop]


def prop_set(connection, sender, path, interface, prop, value):
    objects[path][interface][prop] = value
    bus.emit_signal(None, path, "org.freedesktop.DBus.Properties", "PropertiesChanged",
                    v("(sa{sv}as)", (interface, {prop: value}, [])))
    return True


def register(path, interface, body):
    xml = f'<node><interface name="{interface}">{body}</interface></node>'
    info = Gio.DBusNodeInfo.new_for_xml(xml)
    return bus.register_object(path, info.interfaces[0], method, prop_get, prop_set)


def m(name, inputs=(), outputs=()):
    args = "".join(f'<arg type="{t}" direction="in"/>' for t in inputs)
    args += "".join(f'<arg type="{t}" direction="out"/>' for t in outputs)
    return f'<method name="{name}">{args}</method>'


for name in ["org.bluez", "org.bluez.obex", "org.freedesktop.Notifications", NM, "org.blueman.Mechanism"]:
    assert call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", "(su)", (name, 0))[0] == 1
register("/", "org.freedesktop.DBus.ObjectManager", m("GetManagedObjects", outputs=["a{oa{sa{sv}}}"]))
register("/org/bluez", "org.bluez.AgentManager1", m("RegisterAgent", ["o", "s"]) + m("RequestDefaultAgent", ["o"]) + m("UnregisterAgent", ["o"]))
register("/org/bluez/obex", "org.bluez.obex.AgentManager1", m("RegisterAgent", ["o"]) + m("UnregisterAgent", ["o"]))
register("/org/freedesktop/Notifications", "org.freedesktop.Notifications", m("Notify", ["s", "u", "s", "s", "s", "as", "a{sv}", "i"], ["u"]))
register("/org/blueman/mechanism", "org.blueman.Mechanism", m("SetRfkillState", ["b"]))
register(NM_PATH, NM, m("GetDeviceByIpIface", ["s"], ["o"]) + m("ActivateConnection", ["o", "o", "o"], ["o"]) + m("DeactivateConnection", ["o"]))
register(NM_PATH + "/Settings", NM + ".Settings", m("ListConnections", outputs=["ao"]) + m("AddConnection", ["a{sa{sv}}"], ["o"]))
for path, interfaces in objects.items():
    for interface, props in interfaces.items():
        body = "".join(f'<property name="{name}" type="{value.get_type_string()}" access="readwrite"/>' for name, value in props.items())
        if interface == "org.bluez.Device1":
            body += m("Connect") + m("Disconnect") + m("ConnectProfile", ["s"]) + m("DisconnectProfile", ["s"])
        register(path, interface, body)


def wait(predicate, message):
    for _ in range(100):
        if predicate():
            return
        time.sleep(0.03)
    raise AssertionError(message)


def worker():
    process = None
    try:
        snapshot = subprocess.run([sys.argv[1], "--inspect"], capture_output=True, text=True, timeout=10)
        assert snapshot.returncode == 0, snapshot.stderr
        assert "Adapters: 1" in snapshot.stdout
        process = subprocess.Popen([sys.argv[1]], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        assert registered.wait(10), "pairing agent was not registered"
        assert obex_registered.wait(5), "OBEX agent was not registered"
        assert call(NAME, PATH, NAME, "GetIconName") == ("blueman-active",)
        tooltip = call(NAME, PATH, NAME + ".StatusIcon", "GetToolTipText")[0]
        assert "Test mouse" in tooltip and "75%" in tooltip, tooltip
        assert "TransferService" in call(NAME, PATH, NAME, "QueryPlugins")[0]
        call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("ShowConnected", False))
        assert call(NAME, PATH, NAME, "GetIconName") == ("blueman-tray",)
        call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("ShowConnected", True))
        assert call(NAME, PATH, NAME, "GetIconName") == ("blueman-active",)
        menu = call(NAME, PATH, NAME + ".Menu", "GetMenu")[0]
        disconnect = next(row for row in menu if row.get("text", "").startswith("Disconnect"))
        call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", ([disconnect["id"]],))
        assert ("Disconnect", ()) in calls
        for indexes in ([], [-1], [disconnect["id"], 999]):
            try:
                call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", (indexes,))
                raise AssertionError("invalid menu indexes were accepted")
            except GLib.Error:
                pass
        call(NAME, PATH, NAME + ".PowerManager", "SetBluetoothStatus", "(b)", (False,))
        wait(lambda: call(NAME, PATH, NAME, "GetBluetoothStatus") == (False,), "power update not observed")
        call(NAME, PATH, NAME, "SetBluetoothStatus", "(b)", (True,))
        call(NAME, PATH, NAME, "ConnectService", "(os)", (DEVICE, "00000000-0000-0000-0000-000000000000"))
        assert ("Connect", ()) in calls
        call(NAME, PATH, NAME, "ConnectService", "(os)", (DEVICE, "00001116-0000-1000-8000-00805f9b34fb"))
        assert any(name == "ActivateConnection" for name, _ in calls)
        call(NAME, PATH, NAME, "DisconnectService", "(osd)", (DEVICE, "00001116-0000-1000-8000-00805f9b34fb", 0.0))
        assert any(name == "DeactivateConnection" for name, _ in calls)
        call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ReleaseName", "(s)", ("org.bluez",))
        wait(lambda: call(NAME, PATH, NAME, "GetBluetoothStatus") == (False,), "BlueZ disappearance was not handled")
        registered.clear()
        call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", "(su)", ("org.bluez", 0))
        assert registered.wait(3), "pairing agent did not recover after BlueZ restart"
        assert call(NAME, PATH, NAME, "GetIconName") == ("blueman-active",)
        rogue = Gio.DBusConnection.new_for_address_sync(os.environ["DBUS_SESSION_BUS_ADDRESS"], Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        try:
            call(agent[0], agent[1], "org.bluez.Agent1", "RequestAuthorization", "(o)", (DEVICE,), connection=rogue)
            raise AssertionError("unauthorized sender reached pairing agent")
        except GLib.Error as error:
            assert "Rejected" in str(error)
        try:
            call(obex_agent[0], obex_agent[1], "org.bluez.obex.Agent1", "AuthorizePush", "(o)", (OBEX_TRANSFER,), connection=rogue)
            raise AssertionError("unauthorized sender reached OBEX agent")
        except GLib.Error as error:
            assert "Rejected" in str(error)
        rogue.close_sync(None)
        pending_result = []
        pending_done = threading.Event()
        def request_pairing():
            try:
                call(agent[0], agent[1], "org.bluez.Agent1", "RequestConfirmation", "(ou)", (DEVICE, 123456))
                pending_result.append("accepted")
            except GLib.Error as error:
                pending_result.append(str(error))
            pending_done.set()
        threading.Thread(target=request_pairing, daemon=True).start()
        time.sleep(0.2)
        assert not pending_done.is_set(), pending_result
        call(agent[0], agent[1], "org.bluez.Agent1", "Cancel")
        assert pending_done.wait(3) and "Canceled" in pending_result[0], pending_result
        service_results = []
        service_done = [threading.Event(), threading.Event()]
        def authorize_service(index):
            try:
                call(agent[0], agent[1], "org.bluez.Agent1", "AuthorizeService", "(os)", (DEVICE, f"0000110{index + 1}-0000-1000-8000-00805f9b34fb"))
                service_results.append("accepted")
            except GLib.Error as error:
                service_results.append(str(error))
            service_done[index].set()
        for index in range(2):
            threading.Thread(target=authorize_service, args=(index,), daemon=True).start()
        time.sleep(0.2)
        assert not any(event.is_set() for event in service_done), service_results
        bus.emit_signal(None, DEVICE, "org.freedesktop.DBus.Properties", "PropertiesChanged", v("(sa{sv}as)", ("org.bluez.Device1", {"Paired": v("b", True)}, [])))
        time.sleep(0.1)
        assert not any(event.is_set() for event in service_done), service_results
        call(agent[0], agent[1], "org.bluez.Agent1", "Cancel")
        assert all(event.wait(3) for event in service_done) and all("Canceled" in result for result in service_results), service_results
        objects[OBEX_TRANSFER]["org.bluez.obex.Transfer1"]["Name"] = v("s", "../escape")
        try:
            call(obex_agent[0], obex_agent[1], "org.bluez.obex.Agent1", "AuthorizePush", "(o)", (OBEX_TRANSFER,))
            raise AssertionError("path traversal filename was accepted")
        except GLib.Error as error:
            assert "Rejected" in str(error), error
        objects[OBEX_TRANSFER]["org.bluez.obex.Transfer1"]["Name"] = v("s", "test.txt")
        # Trust on one local adapter must not silently authorize another adapter.
        objects[OBEX_SESSION]["org.bluez.obex.Session1"]["Source"] = v("s", "00:00:00:00:00:00")
        transfer_result = []
        transfer_done = threading.Event()
        def incoming_request():
            try:
                call(obex_agent[0], obex_agent[1], "org.bluez.obex.Agent1", "AuthorizePush", "(o)", (OBEX_TRANSFER,))
                transfer_result.append("accepted")
            except GLib.Error as error:
                transfer_result.append(str(error))
            transfer_done.set()
        threading.Thread(target=incoming_request, daemon=True).start()
        time.sleep(0.2)
        assert not transfer_done.is_set(), transfer_result
        call(obex_agent[0], obex_agent[1], "org.bluez.obex.Agent1", "Cancel")
        assert transfer_done.wait(3) and "Canceled" in transfer_result[0], transfer_result
        objects[OBEX_SESSION]["org.bluez.obex.Session1"]["Source"] = v("s", "AA:BB:CC:DD:EE:FF")
        accepted = pathlib.Path(call(obex_agent[0], obex_agent[1], "org.bluez.obex.Agent1", "AuthorizePush", "(o)", (OBEX_TRANSFER,))[0])
        assert accepted.parent.parent == root_path and accepted.name == "test.txt", accepted
        accepted.write_text("data")
        (shared / "test.txt").write_text("existing")
        bus.emit_signal(None, OBEX_TRANSFER, "org.freedesktop.DBus.Properties", "PropertiesChanged", v("(sa{sv}as)", ("org.bluez.obex.Transfer1", {"Status": v("s", "complete")}, [])))
        wait(lambda: len(list(shared.iterdir())) == 2, "incoming file was not moved")
        assert (shared / "test.txt").read_text() == "existing"
        assert any(path.read_text() == "data" for path in shared.iterdir())
        process.terminate()
        assert process.wait(timeout=5) == 0
        _, stderr = process.communicate()
        assert not stderr, stderr
        process = None
        print("PASS: state, both APIs, menus, plugin changes, power, profiles, NM PAN, BlueZ restart, pairing sender checks/cancel, OBEX authorization and no-overwrite delivery")
    except Exception:
        failures.append(traceback.format_exc())
    finally:
        if process is not None:
            process.terminate()
            _, stderr = process.communicate(timeout=5)
            if stderr:
                failures.append(stderr)
        GLib.idle_add(loop.quit)


threading.Thread(target=worker, daemon=True).start()
loop.run()
root.cleanup()
if failures:
    sys.exit("\n".join(failures))
