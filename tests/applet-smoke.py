#!/usr/bin/python3
"""Isolated applet integration test; run under dbus-run-session and xvfb-run."""
import os
import pathlib
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import xml.etree.ElementTree as ET
from gi.repository import Gio, GLib

os.environ.update(DBUS_SYSTEM_BUS_ADDRESS=os.environ["DBUS_SESSION_BUS_ADDRESS"],
                  GSETTINGS_BACKEND="memory", GIO_USE_VFS="local", NO_AT_BRIDGE="1")
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
loop = GLib.MainLoop()
W830 = "--w830" in sys.argv
PROFILE_RELOAD = "--profile-reload" in sys.argv
LIFECYCLE = "--lifecycle" in sys.argv
AUTOCONNECT_RETRY = "--autoconnect-retry" in sys.argv
AUTOCONNECT = "--autoconnect" in sys.argv or AUTOCONNECT_RETRY
CONNECTIONS = "--connections" in sys.argv
connection_ops = []
connection_active = {"count": 0, "maximum": 0}
MODEL = "W830NB" if W830 else "W820NB"
SOUND_TOGGLE = "Game mode"
NOISE_ANC, NOISE_AMBIENT, NOISE_NORMAL = (1, 4, 5) if W830 else (2, 3, 1)
ADAPTER = "/org/bluez/hci0"
DEVICE = ADAPTER + "/dev_01_23_45_67_89_AB"
M650 = ADAPTER + "/dev_01_23_45_67_89_AE"
PEBBLE = ADAPTER + "/dev_01_23_45_67_89_AF"
RECENT = ADAPTER + "/dev_01_23_45_67_89_B0"
HEADPHONE = ADAPTER + "/dev_01_23_45_67_89_AC"
BLE = ADAPTER + "/dev_01_23_45_67_89_AA"
SERVICE = BLE + "/service000a"
RX = SERVICE + "/char000b"
TX = SERVICE + "/char000f"
GATT = "org.bluez.GattCharacteristic1"
edifier = {"noise": NOISE_ANC, "ambient": 6, "game": False, "prompt": 10,
           "battery": 58, "firmware": [1, 0, 1], "sleep": 0, "idle": False,
           "idle_supported": True, "powered_off": False, "ignore_sleep": False, "dsp_ready_at": 0.0,
           "connect_failures": 1, "connect_attempts": 0, "ignore_set": False, "ignore_prompt": False, "drop_reply": False, "hold_connect": False, "hold_disconnect": False}
edifier["notify_failures"] = 2 if "--edifier-startup-retry" in sys.argv else 0
edifier["notify_attempts"] = 0
edifier["notify_times"] = []
if "--edifier-on-demand" in sys.argv or "--edifier-startup-retry" in sys.argv:
    edifier["connect_failures"] = 0
if "--edifier-connect-retry-reset" in sys.argv:
    edifier["connect_failures"] = 100
NAME = "org.blueman.Applet"
PATH = "/org/blueman/Applet"
OBEX_SESSION = "/org/bluez/obex/session0"
OBEX_TRANSFER = OBEX_SESSION + "/transfer0"
NM = "org.freedesktop.NetworkManager"
NM_PATH = "/org/freedesktop/NetworkManager"
NM_DEVICE = NM_PATH + "/Devices/1"
NM_ACTIVE = NM_PATH + "/ActiveConnection/1"
calls = []
disconnected = []
notifications = {}
notification_ids = {"next": 1}
agent = []
obex_agent = []
tray_registrations = []
registered = threading.Event()
obex_registered = threading.Event()
failures = []
root = tempfile.TemporaryDirectory(prefix="blueman-rs-test-")
root_path = pathlib.Path(root.name)
# Keep profile compilation/cache writes inside the test's private directory.
profile_source = pathlib.Path(__file__).resolve().parent.parent / "profiles"
profile_cache = root_path / "profile-cache"
profile_compiler = pathlib.Path(sys.argv[1]).resolve().with_name("blueman-rs-profilec")
if PROFILE_RELOAD:
    private_source = root_path / "profile-source"
    shutil.copytree(profile_source, private_source)
    profile_source = private_source
    compiler_started = root_path / "compiler-started"
    real_compiler = profile_compiler
    profile_compiler = root_path / "slow-profilec"
    profile_compiler.write_text("#!/usr/bin/python3\nimport os, pathlib, sys, time\n"
        + "if pathlib.Path(sys.argv[2], 'current').is_symlink():\n"
        + f"    pathlib.Path({str(compiler_started)!r}).write_text('running')\n    time.sleep(2)\n"
        + f"os.execv({str(real_compiler)!r}, [{str(real_compiler)!r}, *sys.argv[1:]])\n")
    profile_compiler.chmod(0o755)
os.environ.update(BLUEMAN_RS_PROFILE_SOURCE=str(profile_source),
                  BLUEMAN_RS_PROFILE_CACHE=str(profile_cache),
                  BLUEMAN_RS_PROFILE_COMPILER=str(profile_compiler))
shared = root_path / "shared"
shared.mkdir()
shutil.copy("/usr/share/glib-2.0/schemas/org.blueman.gschema.xml", root_path)
extra_settings = ""
if LIFECYCLE or AUTOCONNECT or CONNECTIONS:
    extra_settings = "[org.blueman.general]\nplugin-list=['!Edifier', '!Logitech', '!StatusIcon']\n"
if LIFECYCLE:
    extra_settings += "[org.blueman.network]\nnap-enable=true\n"
if AUTOCONNECT:
    schema_path = root_path / "org.blueman.gschema.xml"
    schema_xml = ET.parse(schema_path)
    schema = schema_xml.find("./schema[@id='org.blueman.plugins.autoconnect']")
    if schema.find("./key[@name='interval']") is None:
        ET.SubElement(ET.SubElement(schema, "key", name="interval", type="i"), "default").text = "30"
    schema_xml.write(schema_path)
    extra_settings += ("[org.blueman.plugins.autoconnect]\ninterval=30\n"
        "services=[('01:23:45:67:89:B0', '00000000-0000-0000-0000-000000000000')]\n")
(root_path / "99-test.gschema.override").write_text(
    f"[org.blueman.transfer]\nopp-accept=true\nshared-path='{shared}'\n"
    + extra_settings +
    "[org.blueman.plugins.recentconns]\nmax-items=1\n"
    "recent-connections=[{'address': '01:23:45:67:89:AB', 'adapter': 'AA:BB:CC:DD:EE:FF', 'alias': 'Test mouse', 'time': '3'}, "
    "{'address': '01:23:45:67:89:AA', 'adapter': 'AA:BB:CC:DD:EE:FF', 'alias': 'EDIFIER BLE', 'time': '2'}, "
    "{'address': '01:23:45:67:89:B0', 'adapter': 'AA:BB:CC:DD:EE:FF', 'alias': 'Offline device', 'time': '1'}]\n")
subprocess.run(["glib-compile-schemas", root.name], check=True)
os.environ["GSETTINGS_SCHEMA_DIR"] = root.name


def v(signature, value):
    return GLib.Variant(signature, value)


objects = {
    ADAPTER: {"org.bluez.Adapter1": {"Address": v("s", "AA:BB:CC:DD:EE:FF"),
        "Powered": v("b", True), "Discoverable": v("b", False), "DiscoverableTimeout": v("u", 0)},
        "org.bluez.NetworkServer1": {}},
    DEVICE: {"org.bluez.Device1": {"Address": v("s", "01:23:45:67:89:AB"),
        "Alias": v("s", "Test mouse"), "Icon": v("s", "input-mouse"),
        "Connected": v("b", True), "Trusted": v("b", True), "Class": v("u", 0x580), "Adapter": v("o", ADAPTER)},
        "org.bluez.Battery1": {"Percentage": v("y", 75)}},
    M650: {"org.bluez.Device1": {"Address": v("s", "01:23:45:67:89:AE"),
        "Alias": v("s", "Logi M650"), "Modalias": v("s", "usb:v046DpB02Ad0009"),
        "Connected": v("b", True), "Adapter": v("o", ADAPTER)},
        "org.bluez.Battery1": {"Percentage": v("y", 65)}},
    PEBBLE: {"org.bluez.Device1": {"Address": v("s", "01:23:45:67:89:AF"),
        "Alias": v("s", "Logitech Pebble"), "Modalias": v("s", "usb:v046DpB021d0007"),
        "Connected": v("b", True), "Adapter": v("o", ADAPTER)},
        "org.bluez.Battery1": {"Percentage": v("y", 100)}},
    RECENT: {"org.bluez.Device1": {"Address": v("s", "01:23:45:67:89:B0"),
        "Alias": v("s", "Offline device"), "Connected": v("b", False), "Adapter": v("o", ADAPTER)}},
    OBEX_SESSION: {"org.bluez.obex.Session1": {"Destination": v("s", "01:23:45:67:89:AB"),
        "Source": v("s", "AA:BB:CC:DD:EE:FF"), "Root": v("s", root.name)}},
    OBEX_TRANSFER: {"org.bluez.obex.Transfer1": {"Name": v("s", "test.txt"), "Session": v("o", OBEX_SESSION),
        "Status": v("s", "queued"), "Size": v("t", 4)}},
    NM_DEVICE: {"org.freedesktop.NetworkManager.Device": {"ActiveConnection": v("o", NM_ACTIVE)}},
    NM_ACTIVE: {"org.freedesktop.NetworkManager.Connection.Active": {"State": v("u", 2)}},
    HEADPHONE: {"org.bluez.Device1": {"Address": v("s", "01:23:45:67:89:AC"), "Alias": v("s", "EDIFIER " + MODEL),
        "Connected": v("b", True), "Adapter": v("o", ADAPTER),
        "UUIDs": v("as", ["0000110b-0000-1000-8000-00805f9b34fb", "4809e001-1a48-11e9-ab14-d663bd873d93" if W830 else "48093801-1a48-11e9-ab14-d663bd873d93"])}, "org.bluez.Battery1": {"Percentage": v("y", 60)}},
    BLE: {"org.bluez.Device1": {"Address": v("s", "01:23:45:67:89:AA"), "Alias": v("s", "EDIFIER BLE"),
        "Trusted": v("b", True), "UUIDs": v("as", ["4809e001-1a48-11e9-ab14-d663bd873d93" if W830 else "48093801-1a48-11e9-ab14-d663bd873d93"]),
        "Connected": v("b", False), "ServicesResolved": v("b", True), "Adapter": v("o", ADAPTER)}},
    SERVICE: {"org.bluez.GattService1": {"Device": v("o", BLE), "UUID": v("s", "4809e001-1a48-11e9-ab14-d663bd873d93" if W830 else "48093801-1a48-11e9-ab14-d663bd873d93")}},
    RX: {GATT: {"Service": v("o", SERVICE), "UUID": v("s", "48090001-1a48-11e9-ab14-d663bd873d93"),
        "Flags": v("as", ["read", "notify"]), "Value": v("ay", []), "Notifying": v("b", False)}},
    TX: {GATT: {"Service": v("o", SERVICE), "UUID": v("s", "48090002-1a48-11e9-ab14-d663bd873d93"), "Flags": v("as", ["write"])}}
}


def edifier_notify(payload, head=0xBB):
    if W830:
        command, *body = payload
        if command in (0xCC, 0xC1): body = [16, body[0]] + (body[1:] if body[0] == NOISE_AMBIENT else [])
        if command == 0x08: body.append(6)
        data = bytes([head, 0xEC, command, len(body) >> 8, len(body) & 255] + [b ^ 0xA5 for b in body])
        data += bytes([sum(data) & 255])
    else:
        data = bytes([head, len(payload)]) + bytes(payload)
        data += (8217 + sum(data)).to_bytes(2, "big")
    for chunk in (data[:2], data[2:]):
        bus.emit_signal(None, RX, "org.freedesktop.DBus.Properties", "PropertiesChanged",
            v("(sa{sv}as)", (GATT, {"Value": v("ay", list(chunk))}, [])))


def call(dest, path, interface, method, signature=None, args=(), connection=bus):
    return connection.call_sync(dest, path, interface, method,
        v(signature, args) if signature else None, None, Gio.DBusCallFlags.NONE, 15000, None).unpack()


def method(connection, sender, path, interface, member, parameters, invocation):
    args = parameters.unpack()
    calls.append((member, args))
    if member == "RegisterStatusNotifierItem":
        tray_registrations.append((sender, args[0]))
    if AUTOCONNECT_RETRY and path == RECENT and member == "Connect":
        connection_ops.append(time.monotonic())
        invocation.return_dbus_error("org.bluez.Error.Failed", "device is powered off")
        return
    if CONNECTIONS and path == RECENT and member in ("Connect", "Disconnect", "ConnectProfile", "DisconnectProfile"):
        connection_ops.append((member, args))
        connection_active["count"] += 1
        connection_active["maximum"] = max(connection_active["maximum"], connection_active["count"])
        def complete():
            connection_active["count"] -= 1
            invocation.return_value(v("()", ()))
            return False
        GLib.timeout_add(800, complete)
        return
    if member == "Disconnect":
        disconnected.append(path)
    if member == "Connect" and path == BLE:
        edifier["connect_attempts"] += 1
        if edifier["connect_failures"]:
            edifier["connect_failures"] -= 1
            invocation.return_dbus_error("org.bluez.Error.Failed", "temporary connection failure")
            return
        def finish_connect():
            prop_set(None, None, BLE, "org.bluez.Device1", "Connected", v("b", True))
            prop_set(None, None, BLE, "org.bluez.Device1", "ServicesResolved", v("b", True))
            invocation.return_value(v("()", ()))
            return False
        if edifier["hold_connect"]:
            GLib.timeout_add(3000, finish_connect)
        else:
            finish_connect()
        return
    if member == "Disconnect" and path == BLE:
        if edifier["hold_disconnect"]:
            def finish_disconnect():
                prop_set(None, None, BLE, "org.bluez.Device1", "Connected", v("b", False))
                invocation.return_value(v("()", ()))
                return False
            GLib.timeout_add(1500, finish_disconnect)
            return
        prop_set(None, None, BLE, "org.bluez.Device1", "Connected", v("b", False))
        invocation.return_value(v("()", ()))
        return
    if interface == GATT:
        if member == "StartNotify":
            edifier["notify_attempts"] += 1
            edifier["notify_times"].append(time.monotonic())
            if edifier["notify_failures"]:
                edifier["notify_failures"] -= 1
                invocation.return_dbus_error("org.bluez.Error.Failed", "temporary notification failure")
                return
            objects[RX][GATT]["Notifying"] = v("b", True)
        elif member == "StopNotify":
            objects[RX][GATT]["Notifying"] = v("b", False)
        elif member == "WriteValue":
            data = bytes(args[0])
            if W830:
                assert data[:2] == bytes([0xAA, 0xEC]) and int.from_bytes(data[3:5], "big") == len(data) - 6
                assert data[-1] == sum(data[:-1]) & 255
                payload = bytes([data[2]] + [b ^ 0xA5 for b in data[5:-1]])
                if payload[0] == 0xC1:
                    assert payload[1] == 16, "W830 noise setter requires its profile prefix"
                    assert len(payload) == (4 if payload[2] == NOISE_AMBIENT else 3)
                    payload = bytes([0xC1]) + payload[2:]
                if payload[0] == 9:
                    assert payload in (bytes([9, 0]), bytes([9, 1, 6])), "W830 gaming-on requires its mode parameter"
                    payload = payload[:2]
            else:
                assert data[0] == 0xAA and data[1] == len(data) - 4
                assert int.from_bytes(data[-2:], "big") == 8217 + sum(data[:-2])
                payload = data[2:-2]
            response = None
            if payload == bytes([0xC8]): response = [0xC8, 1, 0x23, 0x45, 0x67, 0x89, 0xAC]
            elif payload == bytes([0xCC]): response = [0xCC, edifier["noise"], edifier["ambient"]]
            elif payload == bytes([0x08]): response = [0x08, int(edifier["game"])]
            elif payload == bytes([0x05]): response = [0x05, edifier["prompt"]]
            elif payload == bytes([0xC6]): response = [0xC6] + edifier["firmware"]
            elif payload == bytes([0xD0]): response = [0xD0, edifier["battery"]]
            elif payload == bytes([0x43]) and W830: response = [0x43, 8, 4] + [value for index, frequency in enumerate([100, 2000, 4000, 8000]) for value in [index, 0, frequency >> 8, frequency & 255, 6, 7]]
            elif payload == bytes([0xD3]): response = [0xD3, 0] + ([edifier["sleep"]] if edifier["sleep"] else [])
            elif payload == bytes([0xD7]):
                if edifier["idle_supported"]: response = [0xD7, int(edifier["idle"])]
            elif payload == bytes([0xD2]):
                edifier["sleep"] = 0
                edifier_notify([0xD2, 1], head=0xCC)
            elif len(payload) == 3 and payload[:2] == bytes([0xD1, 0]) and 1 <= payload[2] <= 180:
                if not edifier["ignore_sleep"]: edifier["sleep"] = payload[2]
                edifier_notify([0xD1, 1], head=0xCC)
            elif len(payload) == 2 and payload[0] == 0xD6 and payload[1] in (0, 1):
                assert edifier["idle_supported"], "attempted to set unreported idle-off state"
                edifier["idle"] = bool(payload[1]); response = list(payload)
            elif payload == bytes([0xCE]):
                edifier["powered_off"] = True
                def disconnect():
                    prop_set(None, None, BLE, "org.bluez.Device1", "Connected", v("b", False))
                    prop_set(None, None, HEADPHONE, "org.bluez.Device1", "Connected", v("b", False))
                    return False
                GLib.timeout_add(50, disconnect)
                invocation.return_dbus_error("org.bluez.Error.NotConnected", "link closed during power-off")
                return
            elif len(payload) == 2 and payload[0] == 0xC1 and payload[1] in (NOISE_ANC, NOISE_AMBIENT, NOISE_NORMAL):
                if not edifier["ignore_set"]:
                    changed = edifier["noise"] != payload[1]
                    edifier["noise"] = payload[1]
                    if W830 and changed: edifier["dsp_ready_at"] = time.monotonic() + 1.5
                response = [0xC1, edifier["noise"], edifier["ambient"]]
            elif len(payload) == 3 and payload[:2] == bytes([0xC1, NOISE_AMBIENT]) and 3 <= payload[2] <= 9:
                changed = edifier["noise"] != NOISE_AMBIENT
                edifier["noise"] = NOISE_AMBIENT; edifier["ambient"] = payload[2]
                if W830 and changed: edifier["dsp_ready_at"] = time.monotonic() + 1.5
                response = list(payload)
            elif len(payload) == 2 and payload[0] == 6 and 0 <= payload[1] <= 15:
                if not edifier["ignore_prompt"]: edifier["prompt"] = payload[1]
                response = [6, edifier["prompt"]]
            elif len(payload) == 2 and payload[0] == 9 and payload[1] in (0, 1):
                enabled = bool(payload[1])
                if W830 and time.monotonic() < edifier["dsp_ready_at"]:
                    response = None
                elif W830:
                    def apply_scene():
                        edifier["game"] = enabled
                        edifier_notify([8, int(enabled)])
                        return False
                    GLib.timeout_add(450, apply_scene)
                else:
                    edifier["game"] = enabled
                if not W830 or time.monotonic() >= edifier["dsp_ready_at"]: response = [9, payload[1]]
            else: raise AssertionError(f"Unexpected BLE command: {payload.hex()}")
            if response is not None and not edifier["drop_reply"]: edifier_notify(response)
        result = v("()", ())
    elif member == "GetManagedObjects":
        result = v("(a{oa{sa{sv}}})", ({path: interfaces for path, interfaces in objects.items() if path.startswith("/org/bluez/hci")},))
    elif member == "RegisterAgent":
        (obex_agent if "obex" in interface else agent)[:] = [sender, args[0]]
        (obex_registered if "obex" in interface else registered).set()
        result = v("()", ())
    elif member == "Notify":
        replacement = args[1]
        if replacement and replacement in notifications:
            notification_id = replacement
        else:
            notification_id = notification_ids["next"]
            notification_ids["next"] += 1
        notifications[notification_id] = args
        result = v("(u)", (notification_id,))
    elif member == "CloseNotification":
        notifications.pop(args[0], None)
        bus.emit_signal(None, "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "NotificationClosed", v("(uu)", (args[0], 3)))
        result = v("()", ())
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
if LIFECYCLE:
    watcher = "org.kde.StatusNotifierWatcher"
    assert call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
        "RequestName", "(su)", (watcher, 0))[0] == 1
    register("/StatusNotifierWatcher", watcher, m("RegisterStatusNotifierItem", ["s"]))
register("/", "org.freedesktop.DBus.ObjectManager", m("GetManagedObjects", outputs=["a{oa{sa{sv}}}"]))
register("/org/bluez", "org.bluez.AgentManager1", m("RegisterAgent", ["o", "s"]) + m("RequestDefaultAgent", ["o"]) + m("UnregisterAgent", ["o"]))
register("/org/bluez/obex", "org.bluez.obex.AgentManager1", m("RegisterAgent", ["o"]) + m("UnregisterAgent", ["o"]))
register("/org/freedesktop/Notifications", "org.freedesktop.Notifications", m("Notify", ["s", "u", "s", "s", "s", "as", "a{sv}", "i"], ["u"]) + m("CloseNotification", ["u"]))
register("/org/blueman/mechanism", "org.blueman.Mechanism", m("SetRfkillState", ["b"])
    + m("ReloadNetwork") + m("OpenRFCOMM", ["d"]) + m("CloseRFCOMM", ["d"]))
register(NM_PATH, NM, m("GetDeviceByIpIface", ["s"], ["o"]) + m("ActivateConnection", ["o", "o", "o"], ["o"]) + m("DeactivateConnection", ["o"]))
register(NM_PATH + "/Settings", NM + ".Settings", m("ListConnections", outputs=["ao"]) + m("AddConnection", ["a{sa{sv}}"], ["o"]))
for path, interfaces in objects.items():
    for interface, props in interfaces.items():
        body = "".join(f'<property name="{name}" type="{value.get_type_string()}" access="readwrite"/>' for name, value in props.items())
        if interface == "org.bluez.Device1":
            body += m("Connect") + m("Disconnect") + m("ConnectProfile", ["s"]) + m("DisconnectProfile", ["s"])
        if interface == GATT:
            body += m("StartNotify") + m("StopNotify") + m("WriteValue", ["ay", "a{sv}"])
        if interface == "org.bluez.NetworkServer1":
            body += m("Register", ["s", "s"]) + m("Unregister", ["s"])
        register(path, interface, body)


def wait(predicate, message, timeout=6):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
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
        assert not profile_cache.exists(), "--inspect wrote profile cache"
        process = subprocess.Popen([sys.argv[1]], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        assert registered.wait(10), "pairing agent was not registered"
        assert (profile_cache / "current" / "index.bin").is_file(), "daemon did not compile profile database"
        assert obex_registered.wait(5), "OBEX agent was not registered"
        if CONNECTIONS:
            results = []
            workers = []
            all_profiles = "00000000-0000-0000-0000-000000000000"
            audio = "0000110b-0000-1000-8000-00805f9b34fb"
            def request(method, uuid):
                try:
                    signature = "(os)" if method == "ConnectService" else "(osd)"
                    args = (RECENT, uuid) if method == "ConnectService" else (RECENT, uuid, 0.0)
                    call(NAME, PATH, NAME, method, signature, args)
                    results.append("ok")
                except GLib.Error as error:
                    results.append(str(error))
            def start(method, uuid):
                worker = threading.Thread(target=request, args=(method, uuid), daemon=True)
                workers.append(worker)
                worker.start()
                time.sleep(0.1)
            start("ConnectService", all_profiles)
            wait(lambda: len(connection_ops) == 1, "connection did not start")
            start("ConnectService", all_profiles)
            start("DisconnectService", all_profiles)
            start("ConnectService", all_profiles)
            start("ConnectService", audio)
            start("ConnectService", audio)
            for worker in workers:
                worker.join(10)
                assert not worker.is_alive(), "connection request hung"
            assert results == ["ok"] * 6, results
            assert connection_ops == [("Connect", ()), ("Disconnect", ()), ("Connect", ()), ("ConnectProfile", (audio,))], connection_ops
            assert connection_active["maximum"] == 1, connection_active
            # A late reply from an old device object cannot satisfy a new request.
            start("ConnectService", all_profiles)
            wait(lambda: len(connection_ops) == 5, "delayed connection did not start")
            bus.emit_signal(None, "/", "org.freedesktop.DBus.ObjectManager", "InterfacesRemoved",
                v("(oas)", (RECENT, ["org.bluez.Device1"])))
            workers[-1].join(3)
            assert "unavailable" in results[-1], results
            bus.emit_signal(None, "/", "org.freedesktop.DBus.ObjectManager", "InterfacesAdded",
                v("(oa{sa{sv}})", (RECENT, objects[RECENT])))
            time.sleep(0.2)
            start("ConnectService", all_profiles)
            workers[-1].join(3)
            assert results[-1] == "ok", results
            assert len(connection_ops) == 6, connection_ops
            previous = len(connection_ops)
            start("ConnectService", all_profiles)
            wait(lambda: len(connection_ops) == previous + 1, "connection before restart did not start")
            start("ConnectService", all_profiles)
            start("ConnectService", audio)
            call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ReleaseName", "(s)", ("org.bluez",))
            wait(lambda: call(NAME, PATH, NAME, "GetBluetoothStatus") == (False,), "BlueZ disappearance was not handled")
            for worker in workers[-3:]:
                worker.join(3)
                assert not worker.is_alive(), "restart left a connection request waiting"
            assert all("unavailable" in result for result in results[-3:]), results
            assert len(connection_ops) == previous + 1, "queued request survived daemon loss"
            registered.clear()
            call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", "(su)", ("org.bluez", 0))
            assert registered.wait(3), "applet did not recover after restart"
            start("ConnectService", all_profiles)
            workers[-1].join(3)
            assert results[-1] == "ok", results
            print("PASS: connection serialization, duplicate joining, FIFO profiles, stale replies and BlueZ restart")
            return
        if "--edifier-connect-retry-reset" in sys.argv:
            wait(lambda: edifier["connect_attempts"] == 1, "initial connection was not attempted")
            call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("Edifier", False))
            time.sleep(6)
            assert edifier["connect_attempts"] == 1, "disabled plugin kept reconnecting"
            edifier["connect_failures"] = 0
            call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("Edifier", True))
            wait(lambda: edifier["notify_attempts"] == 1
                and not objects[BLE]["org.bluez.Device1"]["Connected"].unpack(),
                "new initialization retained the failed connection's backoff", timeout=5)
            process.terminate()
            _, stderr = process.communicate(timeout=5)
            process = None
            assert stderr.splitlines() == [
                "blueman-rs: Edifier BLE reconnect: GDBus.Error:org.bluez.Error.Failed: temporary connection failure"], stderr
            print("PASS: disabling Edifier clears retry history without an established BLE session")
            return
        if LIFECYCLE:
            call(NAME, PATH, NAME, "DisconnectService", "(osd)",
                (DEVICE, "00001101-0000-1000-8000-00805f9b34fb", 7.0))
            assert ("CloseRFCOMM", (7.0,)) in calls
            registrations = lambda: sum(member == "Register" for member, _ in calls)
            wait(lambda: registrations() == 1, "initial NAP registration missing")
            for removed in (["org.bluez.NetworkServer1"], list(objects[ADAPTER])):
                saved = {interface: objects[ADAPTER].pop(interface) for interface in removed}
                bus.emit_signal(None, "/", "org.freedesktop.DBus.ObjectManager", "InterfacesRemoved",
                    v("(oas)", (ADAPTER, removed)))
                time.sleep(0.3)
                previous = registrations()
                objects[ADAPTER].update(saved)
                bus.emit_signal(None, "/", "org.freedesktop.DBus.ObjectManager", "InterfacesAdded",
                    v("(oa{sa{sv}})", (ADAPTER, saved)))
                wait(lambda: registrations() == previous + 1, "NAP was not registered after interface returned")
            time.sleep(0.3)
            assert not tray_registrations, "tray registered while StatusIcon was disabled"
            call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("StatusIcon", True))
            assert call(NAME, PATH, NAME, "GetVisibility")[0]
            wait(lambda: tray_registrations, "embedded tray did not register with the panel")
            def tray_call(interface, member, signature=None, args=(), menu=False):
                owner, path = tray_registrations[-1]
                return call(owner, path + ("/menu" if menu else ""), interface, member, signature, args)
            def tray_layout():
                return tray_call("com.canonical.dbusmenu", "GetLayout", "(iias)", (0, -1, []), menu=True)[1]
            owner, _ = tray_registrations[-1]
            assert call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "GetConnectionUnixProcessID", "(s)", (owner,))[0] == process.pid, "tray runs in a separate process"
            duplicate = subprocess.run([sys.argv[1]], capture_output=True, text=True, timeout=5)
            assert duplicate.returncode != 0 and "already running" in duplicate.stderr
            assert process.poll() is None
            initial = tray_layout()
            mouse = next(row for row in initial[2] if row[1].get("label") == "Test mouse")
            disconnect = next(row for row in mouse[2] if row[1].get("label") == "Disconnect")
            tray_call("com.canonical.dbusmenu", "Event", "(isvu)",
                (disconnect[0], "clicked", v("i", 0), 0), menu=True)
            wait(lambda: DEVICE in disconnected, "submenu click did not reach its device action")
            # Neither changing renderer nor a panel restart may restart the application.
            previous = len(tray_registrations)
            call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("StatusNotifierItem", False))
            time.sleep(0.2)
            assert len(tray_registrations) == previous
            assert process.poll() is None
            call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("StatusNotifierItem", True))
            wait(lambda: len(tray_registrations) > previous, "switching from GTK to SNI failed")
            previous = len(tray_registrations)
            call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "ReleaseName", "(s)", (watcher,))
            time.sleep(0.3)
            assert process.poll() is None
            call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "RequestName", "(su)", (watcher, 0))
            wait(lambda: len(tray_registrations) > previous, "panel restart did not restore SNI")
            owner, _ = tray_registrations[-1]
            assert call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "GetConnectionUnixProcessID", "(s)", (owner,))[0] == process.pid
            assert sum(member == "RegisterAgent" and args[-1] == "KeyboardDisplay"
                for member, args in calls) == 1, "panel restart recreated the pairing agent"
            tray_layout()
            call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("StatusIcon", False))
            wait(lambda: not call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "NameHasOwner", "(s)", (owner,))[0], "disabled tray left its connection alive")
            previous = len(tray_registrations)
            call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("StatusIcon", True))
            wait(lambda: len(tray_registrations) > previous, "re-enabling the tray failed")
            exit_row = next(row for row in tray_layout()[2] if row[1].get("label") == "_Exit")
            tray_call("com.canonical.dbusmenu", "Event", "(isvu)",
                (exit_row[0], "clicked", v("i", 0), 0), menu=True)
            assert process.wait(timeout=5) == 0, "tray Exit did not stop the unified application"
            _, stderr = process.communicate()
            assert not stderr, stderr
            process = None
            assert not call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "NameHasOwner", "(s)", (NAME,))[0]
            print("PASS: serial helper signature, NAP hotplug, unified SNI actions and exit, GTK fallback, panel restart")
            return
        if AUTOCONNECT_RETRY:
            wait(lambda: len(connection_ops) == 1, "first automatic connection missing", timeout=36)
            wait(lambda: len(connection_ops) == 2, "second automatic connection missing", timeout=36)
            assert connection_ops[1] - connection_ops[0] >= 28, connection_ops
            time.sleep(32)
            assert len(connection_ops) == 2, "failed device was still retried every minute"
            for _ in range(5):
                bus.emit_signal(None, RECENT, "org.freedesktop.DBus.Properties", "PropertiesChanged",
                    v("(sa{sv}as)", ("org.bluez.Device1", {"RSSI": v("n", -50)}, [])))
            wait(lambda: len(connection_ops) == 3, "fresh sighting did not bypass backoff")
            time.sleep(0.3)
            assert len(connection_ops) == 3, "advertisement burst triggered duplicate retries"
            try:
                call(NAME, PATH, NAME, "ConnectService", "(os)", (RECENT, "00000000-0000-0000-0000-000000000000"))
                raise AssertionError("powered-off device unexpectedly connected")
            except GLib.Error as error:
                assert "powered off" in str(error), error
            assert len(connection_ops) == 4, "manual connection did not bypass backoff"
            print("PASS: automatic failure backoff, sighting cooldown and immediate manual connection")
            return
        if AUTOCONNECT:
            deadline = time.monotonic() + 36
            discovery_path = ADAPTER + "/dev_00_00_00_00_00_01"
            while time.monotonic() < deadline:
                bus.emit_signal(None, "/", "org.freedesktop.DBus.ObjectManager", "InterfacesAdded",
                    v("(oa{sa{sv}})", (discovery_path, {"org.bluez.Device1": {
                        "Address": v("s", "00:00:00:00:00:01"), "Adapter": v("o", ADAPTER)}})))
                time.sleep(2)
                bus.emit_signal(None, "/", "org.freedesktop.DBus.ObjectManager", "InterfacesRemoved",
                    v("(oas)", (discovery_path, ["org.bluez.Device1"])))
                time.sleep(2)
            assert any(member == "Connect" for member, _ in calls), "discovery postponed autoconnect"
            print("PASS: autoconnect timer survives ongoing discovery")
            return
        if "--edifier-startup-retry" in sys.argv:
            def initialized():
                menu = call(NAME, PATH, NAME, "GetMenu")[0]
                row = next((row for row in menu if row.get("text") == "EDIFIER " + MODEL), {})
                return any(item.get("text") == "Noise cancellation" and item.get("toggle_state") == 1
                    for item in row.get("submenu", []))
            wait(lambda: initialized() and not objects[BLE]["org.bluez.Device1"]["Connected"].unpack(),
                "failed initial BLE status read was not retried", timeout=35)
            assert edifier["notify_attempts"] == 3
            first, second, third = edifier["notify_times"]
            assert second - first >= 4 and third - second >= 14, "initialization retries skipped backoff"
            attempts = edifier["connect_attempts"]
            time.sleep(2)
            assert edifier["connect_attempts"] == attempts, "BLE reconnected after successful initialization"
            assert objects[HEADPHONE]["org.bluez.Device1"]["Connected"].unpack()
            print(MODEL + " PASS: failed startup initialization retried; BLE disconnected after recovery")
            return
        if "--edifier-on-demand" in sys.argv:
            def menu():
                return next((row for row in call(NAME, PATH, NAME, "GetMenu")[0]
                    if row.get("text") == "EDIFIER " + MODEL), None)
            def child(text):
                row = menu()
                return next((item for item in row.get("submenu", []) if item.get("text") == text), None) if row else None
            def activate(text):
                row = menu()
                index = next(i for i, item in enumerate(row["submenu"]) if item.get("text") == text)
                call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", ([row["id"], index],))
            wait(lambda: child("Refresh status") and child("Refresh status")["sensitive"]
                and not objects[BLE]["org.bluez.Device1"]["Connected"].unpack(), "initial read did not disconnect", timeout=25)
            audio_menu_id = menu()["id"]
            assert child("Noise cancellation")["toggle_state"] == 1
            assert child("Game mode") is not None
            assert "EDIFIER " + MODEL + " 🔋58%" in call(NAME, PATH, NAME, "GetToolTipText")[0]
            assert not any(member == "Notify" and "EDIFIER BLE" in str(args) for member, args in calls)
            root_before = [(row.get("id"), row.get("text")) for row in call(NAME, PATH, NAME, "GetMenu")[0]]
            edifier["hold_disconnect"] = True
            disconnect_count = disconnected.count(BLE)
            prop_set(None, None, BLE, "org.bluez.Device1", "Connected", v("b", True))
            wait(lambda: disconnected.count(BLE) > disconnect_count, "unexpected BLE connection was not released")
            assert not any(row.get("text") == "EDIFIER BLE" for row in call(NAME, PATH, NAME, "GetMenu")[0]), "temporary BLE link appeared in menu"
            assert [(row.get("id"), row.get("text")) for row in call(NAME, PATH, NAME, "GetMenu")[0]] == root_before, "temporary BLE link changed the top-level menu"
            assert menu()["id"] == audio_menu_id, "BLE connection changed the audio device menu ID"
            tooltip = call(NAME, PATH, NAME, "GetToolTipText")[0]
            assert "EDIFIER BLE" not in tooltip and "EDIFIER " + MODEL + " 🔋58%" in tooltip
            wait(lambda: not objects[BLE]["org.bluez.Device1"]["Connected"].unpack(), "unexpected BLE link remained connected")
            assert menu()["id"] == audio_menu_id, "BLE disconnection changed the audio device menu ID"
            edifier["hold_disconnect"] = False
            previous = edifier["connect_attempts"]
            activate("Ambient sound")
            wait(lambda: not objects[BLE]["org.bluez.Device1"]["Connected"].unpack(), "action left BLE connected")
            assert edifier["connect_attempts"] == previous + 1 and edifier["noise"] == NOISE_AMBIENT
            assert child("Ambient sound")["toggle_state"] == 1
            edifier["battery"] = 80
            activate("Refresh status")
            assert "EDIFIER " + MODEL + " 🔋60%" in call(NAME, PATH, NAME, "GetToolTipText")[0]
            edifier["battery"] = 40
            activate("Refresh status")
            assert "EDIFIER " + MODEL + " 🔋40%" in call(NAME, PATH, NAME, "GetToolTipText")[0]
            assert not objects[BLE]["org.bluez.Device1"]["Connected"].unpack()
            assert objects[HEADPHONE]["org.bluez.Device1"]["Connected"].unpack()
            time.sleep(2)
            assert not objects[BLE]["org.bluez.Device1"]["Connected"].unpack(), "BLE reconnected while idle"
            assert not any(member == "Notify" and "EDIFIER BLE" in str(args) for member, args in calls)
            edifier["connect_failures"] = 1
            previous = edifier["connect_attempts"]
            activate("Refresh status")
            assert edifier["connect_attempts"] == previous + 2, "transient connection failure was not retried"
            assert not objects[BLE]["org.bluez.Device1"]["Connected"].unpack()
            edifier["hold_connect"] = True
            edifier["hold_disconnect"] = True
            result = []
            def refresh_with_notification():
                try:
                    activate("Refresh status")
                except Exception as error:
                    result.append(str(error))
            title = "Updating Edifier " + MODEL
            def progress_notifications():
                return [(notification_id, args) for notification_id, args in list(notifications.items()) if args[3] == title]
            wait(lambda: not progress_notifications(), "previous progress notification did not close")
            thread = threading.Thread(target=refresh_with_notification)
            thread.start()
            wait(lambda: progress_notifications(), "progress notification was not shown")
            notification_id, first = progress_notifications()[0]
            assert len(first[4]) == 12 and set(first[4]) <= {"━", "─"}
            assert first[6]["transient"] and first[6]["suppress-sound"] and "value" not in first[6]
            assert first[5] == [] and first[7] == 0, "progress notification requested flashing action buttons"
            wait(lambda: not child("Refresh status")["sensitive"], "commands were enabled while connecting")
            wait(lambda: progress_notifications() and progress_notifications()[0][1][4] != first[4], "progress did not animate while connecting")
            assert not objects[BLE]["org.bluez.Device1"]["Connected"].unpack()
            notifications.pop(notification_id)
            bus.emit_signal(None, "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "NotificationClosed", v("(uu)", (notification_id, 2)))
            notification_count = sum(member == "Notify" and args[3] == title for member, args in calls)
            thread.join(20)
            assert not thread.is_alive() and not result, result
            assert not progress_notifications(), "progress notification reappeared after dismissal"
            assert sum(member == "Notify" and args[3] == title for member, args in calls) == notification_count
            thread = threading.Thread(target=refresh_with_notification)
            thread.start()
            wait(lambda: progress_notifications(), "second progress notification was not shown")
            notification_id, _ = progress_notifications()[0]
            thread.join(20)
            assert not thread.is_alive() and not result, result
            wait(lambda: notification_id not in notifications, "progress notification stayed open after BLE disconnected")
            assert any(member == "Notify" and args[1] == notification_id and args[4] == "━" * 11 + "─" for member, args in calls), "disconnect progress was not shown"
            edifier["hold_disconnect"] = False
            edifier["hold_connect"] = False
            print(MODEL + " PASS: on-demand connection, cached controls, audio battery and silent BLE notifications")
            return
        assert call(NAME, PATH, NAME, "GetIconName") == ("blueman-active",)
        tooltip = call(NAME, PATH, NAME + ".StatusIcon", "GetToolTipText")[0]
        assert "Test mouse" in tooltip and "75%" in tooltip, tooltip
        assert "TransferService" in call(NAME, PATH, NAME, "QueryPlugins")[0]
        def recent_menu():
            menu = call(NAME, PATH, NAME, "GetMenu")[0]
            index = next(i for i, row in enumerate(menu) if row.get("text") == "Recent _Connections…")
            assert menu[index - 1].get("text") in ("Logitech Pebble", "Offline device", "EDIFIER BLE")
            assert menu[index + 1].get("text") is None
            return menu[index]
        assert [item["text"] for item in recent_menu()["submenu"]] == ["Audio and input profiles on Offline device"]
        prop_set(None, None, RECENT, "org.bluez.Device1", "Connected", v("b", True))
        wait(lambda: not recent_menu()["sensitive"], "connected device remained in recents")
        prop_set(None, None, RECENT, "org.bluez.Device1", "Connected", v("b", False))
        wait(lambda: recent_menu()["sensitive"], "disconnected recent device did not return")
        def logitech_menu(name="Logi M650"):
            return next((row for row in call(NAME, PATH, NAME, "GetMenu")[0] if row.get("text") == name), None)
        def refresh_ready(row):
            return row and any(item.get("text") == "Refresh status" and item["sensitive"] for item in row["submenu"])
        def refresh_mouse(row):
            index = next(i for i, item in enumerate(row["submenu"]) if item.get("text") == "Refresh status")
            call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", ([row["id"], index],))
        wait(lambda: refresh_ready(logitech_menu()), "M650 reader did not finish")
        logi = logitech_menu()
        assert logi["submenu"][0]["text"] == "Mouse settings unavailable", "fake address reached a real mouse"
        assert all(not row["sensitive"] for row in logi["submenu"] if row.get("text") and row["text"] not in ("Refresh status", "Disconnect"))
        refresh_mouse(logi)
        wait(lambda: refresh_ready(logitech_menu()), "M650 refresh stayed busy")
        assert "Logi M650 🔋65%" in call(NAME, PATH, NAME, "GetToolTipText")[0]
        wait(lambda: refresh_ready(logitech_menu("Logitech Pebble")), "Pebble reader did not finish")
        pebble = logitech_menu("Logitech Pebble")
        assert pebble["submenu"][0]["text"] == "Mouse settings unavailable"
        assert "Logitech Pebble 🔋100%" in call(NAME, PATH, NAME, "GetToolTipText")[0]
        refresh_mouse(pebble)
        wait(lambda: refresh_ready(logitech_menu("Logitech Pebble")), "Pebble refresh stayed busy")
        call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("DisconnectItems", False))
        assert refresh_ready(logitech_menu("Logitech Pebble"))
        assert not any(item.get("text") == "Disconnect" for item in logitech_menu("Logitech Pebble")["submenu"])
        call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("DisconnectItems", True))
        call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("Logitech", False))
        assert [row.get("text") for row in logitech_menu()["submenu"]] == ["Disconnect"]
        assert [row.get("text") for row in logitech_menu("Logitech Pebble")["submenu"]] == ["Disconnect"]
        call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("Logitech", True))
        assert logitech_menu() is not None
        prop_set(None, None, M650, "org.bluez.Device1", "Connected", v("b", False))
        wait(lambda: logitech_menu() is None, "M650 information survived disconnection")
        prop_set(None, None, M650, "org.bluez.Device1", "Connected", v("b", True))
        wait(lambda: refresh_ready(logitech_menu()), "M650 did not reload on reconnect")
        def edifier_menu():
            return next((row for row in call(NAME, PATH, NAME, "GetMenu")[0]
                if row.get("text") == "EDIFIER " + MODEL
                and any(item.get("text") == "Refresh status" for item in row.get("submenu", []))), None)
        def edifier_child(text):
            return next(item for item in edifier_menu()["submenu"] if item.get("text") == text)
        def activate_edifier(text):
            row = edifier_menu()
            index = next(index for index, item in enumerate(row["submenu"]) if item.get("text") == text)
            return call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", ([row["id"], index],))
        wait(lambda: edifier_menu() and edifier_menu()["submenu"][4]["sensitive"], "BLE status did not initialize", timeout=20)
        row = edifier_menu()
        assert row["submenu"][-1]["text"] == "Disconnect"
        wait(lambda: not objects[BLE]["org.bluez.Device1"]["Connected"].unpack(), "initial BLE session remained connected")
        assert BLE in disconnected and HEADPHONE not in disconnected
        if PROFILE_RELOAD:
            def generation():
                return (profile_cache / "current").readlink()
            def mouse_has(label):
                row = logitech_menu()
                return row and any(item.get("text") == label for item in row.get("submenu", []))
            def reconnect_mouse(label):
                def attempt():
                    prop_set(None, None, M650, "org.bluez.Device1", "Connected", v("b", False))
                    prop_set(None, None, M650, "org.bluez.Device1", "Connected", v("b", True))
                    return mouse_has(label)
                wait(attempt, "new mouse session did not use reloaded catalogue", timeout=8)
            old_generation = generation()
            edifier["hold_connect"] = True
            command_result = []
            command_done = threading.Event()
            def pending_command():
                try:
                    activate_edifier("Game mode")
                    command_result.append("ok")
                except Exception as error:
                    command_result.append(str(error))
                command_done.set()
            threading.Thread(target=pending_command, daemon=True).start()
            wait(lambda: not edifier_child("Game mode")["sensitive"], "command did not start")
            headset_file = profile_source / ("edifier-w830nb.kdl" if W830 else "edifier-w820nb.kdl")
            headset_file.write_text(headset_file.read_text()
                .replace('"edifier-w830nb"' if W830 else '"edifier-w820nb"', '"edifier-reloaded"')
                .replace('label="Game mode"', 'label="Reloaded game mode"'))
            mouse_file = profile_source / "logitech-m650.kdl"
            mouse_file.write_text(mouse_file.read_text().replace('"Refresh status"', '"Reloaded mouse refresh"'))
            wait(compiler_started.exists, "source edit did not start reload compiler")
            before = time.monotonic()
            call(NAME, PATH, NAME, "GetMenu")
            assert time.monotonic() - before < 1, "compiler blocked GTK/D-Bus"
            wait(lambda: generation() != old_generation, "changed KDL was not published", timeout=10)
            assert command_done.wait(15) and command_result == ["ok"], command_result
            edifier["hold_connect"] = False
            assert edifier_child("Game mode"), "reload replaced a live headset session"
            reconnect_mouse("Reloaded mouse refresh")
            wait(lambda: not (profile_cache / old_generation).exists(), "unleased generation was not collected after reload")
            activate_edifier("Game mode")
            assert edifier_child("Game mode"), "cleanup invalidated an existing session's owned profile"
            # Failed text must keep the current catalogue, not reset to built-ins.
            good_generation = generation()
            compiler_started.unlink(missing_ok=True)
            bad = profile_source / "bad.kdl"
            bad.write_text("device {")
            wait(compiler_started.exists, "invalid source was not noticed")
            time.sleep(2.5)
            assert generation() == good_generation, "invalid reload changed active generation"
            reconnect_mouse("Reloaded mouse refresh")
            bad.unlink()
            # Replace the source directory as an editor/package update could do.
            replacement = root_path / "replacement-source"
            shutil.copytree(profile_source, replacement)
            replacement_headset = replacement / headset_file.name
            replacement_headset.write_text(replacement_headset.read_text().replace('label="Reloaded game mode"', 'label="Replaced game mode"'))
            replacement_mouse = replacement / "logitech-m650.kdl"
            replacement_mouse.write_text(replacement_mouse.read_text().replace('"Reloaded mouse refresh"', '"Replaced mouse refresh"'))
            profile_source.rename(root_path / "old-source")
            replacement.rename(profile_source)
            wait(lambda: generation() != good_generation, "source directory replacement was not rewatched", timeout=10)
            reconnect_mouse("Replaced mouse refresh")
            # Logical headset session ends with the audio connection.
            prop_set(None, None, HEADPHONE, "org.bluez.Device1", "Connected", v("b", False))
            wait(lambda: edifier_menu() is None, "old headset session survived audio disconnect")
            prop_set(None, None, HEADPHONE, "org.bluez.Device1", "Connected", v("b", True))
            wait(lambda: any(item.get("text") == "Replaced game mode" for row in call(NAME, PATH, NAME, "GetMenu")[0]
                if row.get("text") == "EDIFIER " + MODEL for item in row.get("submenu", [])),
                "new headset session did not adopt reloaded profile", timeout=25)
            # Removing a profile preserves an existing mouse session, but disables new sessions.
            previous = generation()
            mouse_file.unlink()
            wait(lambda: generation() != previous, "profile removal was not published", timeout=10)
            assert mouse_has("Replaced mouse refresh"), "profile removal interrupted an existing session"
            def removed_profile_adopted():
                # Publication precedes GTK adoption; each retry starts a genuinely new session.
                prop_set(None, None, M650, "org.bluez.Device1", "Connected", v("b", False))
                prop_set(None, None, M650, "org.bluez.Device1", "Connected", v("b", True))
                return not mouse_has("Replaced mouse refresh")
            wait(removed_profile_adopted, "removed profile created another session")
            # SIGHUP forces a check without publishing an unchanged generation.
            previous = generation()
            process.send_signal(signal.SIGHUP)
            time.sleep(0.6)
            assert generation() == previous
            call(NAME, PATH, NAME, "GetMenu")
            compiler_started.unlink(missing_ok=True)
            headset_file.write_text(headset_file.read_text() + "\n// reload during shutdown\n")
            wait(compiler_started.exists, "shutdown reload did not start")
            process.terminate()
            assert process.wait(timeout=1) == 0, "shutdown waited for reload compiler"
            _, stderr = process.communicate(timeout=5)
            assert "Device profile reload failed" in stderr, stderr
            assert "panicked" not in stderr, stderr
            process = None
            print(MODEL + " PASS: async live profile reload, failed reload retention, directory replacement, session pinning/reconnect, removals and SIGHUP")
            return
        call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("Edifier", False))
        assert edifier_menu() is None
        call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("Edifier", True))
        wait(lambda: edifier_menu() and edifier_menu()["submenu"][4]["sensitive"] and not objects[BLE]["org.bluez.Device1"]["Connected"].unpack(), "Edifier did not reload when re-enabled", timeout=20)
        row = edifier_menu()
        assert [child["toggle_state"] for child in row["submenu"][:3]] == [1, 0, 0]
        assert row["submenu"][4]["toggle_state"] == 0
        assert edifier_child("Firmware: 01.00.01")
        assert not any(item.get("text", "").startswith("Battery") for item in edifier_menu()["submenu"])
        assert "EDIFIER " + MODEL + " 🔋58%" in call(NAME, PATH, NAME, "GetToolTipText")[0]
        edifier["battery"] = 60
        activate_edifier("Refresh status")
        assert "EDIFIER " + MODEL + " 🔋60%" in call(NAME, PATH, NAME, "GetToolTipText")[0]
        edifier["battery"] = 58
        activate_edifier("Refresh status")
        assert edifier_child("Sleep timer: Off") and not edifier["powered_off"]
        activate_edifier("Sleep in 30 min")
        assert edifier["sleep"] == 30 and edifier_child("Sleep timer: 30 min")
        activate_edifier("Sleep timer off")
        assert edifier["sleep"] == 0 and edifier_child("Sleep timer: Off")
        edifier["ignore_sleep"] = True
        try:
            activate_edifier("Sleep in 60 min")
            raise AssertionError("unapplied timer was accepted")
        except GLib.Error as error:
            assert "did not apply the sleep timer" in str(error)
        edifier["ignore_sleep"] = False
        activate_edifier("Idle power-off after 30 min")
        assert edifier["idle"] and edifier_child("Idle power-off after 30 min")["toggle_state"] == 1
        activate_edifier("Idle power-off after 30 min")
        assert not edifier["idle"]
        call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", ([row["id"], 1],))
        assert edifier["noise"] == NOISE_AMBIENT and edifier_menu()["submenu"][1]["toggle_state"] == 1
        call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", ([row["id"], 4],))
        assert edifier["game"] and edifier_menu()["submenu"][4]["toggle_state"] == 1
        assert "Ambient sound" in call(NAME, PATH, NAME, "GetToolTipText")[0]
        assert edifier_child("Ambient strength: +0") and edifier_child("Prompt volume: 10/15")
        activate_edifier("Ambient stronger")
        assert edifier["ambient"] == 7 and edifier["noise"] == NOISE_AMBIENT
        assert edifier_child("Ambient strength: +1")
        activate_edifier("Ambient weaker")
        assert edifier["ambient"] == 6
        edifier["ambient"] = 9
        activate_edifier("Refresh status")
        assert not edifier_child("Ambient stronger")["sensitive"], "ambient maximum was not enforced"
        try:
            activate_edifier("Ambient stronger")
            raise AssertionError("ambient strength exceeded maximum")
        except GLib.Error as error:
            assert "disabled" in str(error)
        activate_edifier("Prompts quieter")
        assert edifier["prompt"] == 9
        activate_edifier("Mute prompts")
        assert edifier["prompt"] == 0 and edifier_child("Mute prompts")["toggle_state"] == 1
        assert not edifier_child("Prompts quieter")["sensitive"]
        activate_edifier("Mute prompts")
        assert edifier["prompt"] == 9 and edifier_child("Mute prompts")["toggle_state"] == 0
        activate_edifier("Prompts louder")
        assert edifier["prompt"] == 10
        edifier["ignore_prompt"] = True
        try:
            activate_edifier("Prompts quieter")
            raise AssertionError("unapplied prompt volume was accepted")
        except GLib.Error as error:
            assert "did not apply prompt volume" in str(error)
        assert edifier_child("Prompt volume: 10/15")
        edifier["ignore_prompt"] = False
        edifier["ignore_set"] = True
        try:
            call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", ([row["id"], 0],))
            raise AssertionError("unapplied noise command was accepted")
        except GLib.Error as error:
            assert "did not apply" in str(error), error
        assert edifier_menu()["submenu"][1]["toggle_state"] == 1
        edifier["ignore_set"] = False
        edifier["drop_reply"] = True
        try:
            activate_edifier("Refresh status")
            raise AssertionError("missing BLE response did not time out")
        except GLib.Error as error:
            assert "did not answer" in str(error), error
        assert edifier_child("Refresh status")["sensitive"], "BLE transaction stayed busy after timeout"
        edifier["drop_reply"] = False
        activate_edifier("Refresh status")
        writes = sum(member == "WriteValue" for member, _ in calls)
        time.sleep(0.2)
        assert sum(member == "WriteValue" for member, _ in calls) == writes, "BLE status was polled while idle"
        edifier["noise"] = NOISE_NORMAL
        activate_edifier("Refresh status")
        assert edifier_menu()["submenu"][2]["toggle_state"] == 1
        assert not objects[BLE]["org.bluez.Device1"]["Connected"].unpack()
        assert edifier_menu() is not None, "cached controls were lost when BLE disconnected"
        call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("ShowConnected", False))
        assert call(NAME, PATH, NAME, "GetIconName") == ("blueman-tray",)
        call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("ShowConnected", True))
        assert call(NAME, PATH, NAME, "GetIconName") == ("blueman-active",)
        menu = call(NAME, PATH, NAME + ".Menu", "GetMenu")[0]
        disconnect = next(row for row in menu if row.get("text") == "Test mouse")
        assert [item.get("text") for item in disconnect["submenu"]] == ["Disconnect"]
        call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", ([disconnect["id"], 0],))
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
        edifier["idle_supported"] = False
        wait(lambda: edifier_menu() and edifier_child("Refresh status")["sensitive"], "Edifier controls did not recover after BlueZ restart", timeout=25)
        activate_edifier("Refresh status")
        assert not edifier_child("Idle power-off after 30 min")["sensitive"]
        assert edifier_child("Idle power-off after 30 min")["toggle_state"] == -1
        try:
            activate_edifier("Idle power-off after 30 min")
            raise AssertionError("unreported idle state was changed")
        except GLib.Error as error:
            assert "disabled" in str(error)
        activate_edifier("Power off headphones")
        wait(lambda: edifier_menu() is None, "remote power-off did not clear BLE controls")
        assert edifier["powered_off"]
        attempts = edifier["connect_attempts"]
        time.sleep(2)
        assert edifier["connect_attempts"] == attempts, "BLE reconnected after headphones powered off"
        writes = [bytes([args[0][2]] + [b ^ 0xA5 for b in args[0][5:-1]]) if W830 else bytes(args[0])[2:-2] for member, args in calls if member == "WriteValue"]
        assert writes[-1] == bytes([0xCE]), "sent a getter after power-off"
        process.terminate()
        assert process.wait(timeout=5) == 0
        _, stderr = process.communicate()
        assert stderr.splitlines() == [
            "blueman-rs: Edifier BLE reconnect: GDBus.Error:org.bluez.Error.Failed: temporary connection failure",
            "blueman-rs: Headphones did not apply the sleep timer",
            "blueman-rs: Headphones did not apply prompt volume",
            "blueman-rs: Headphones did not apply the noise mode",
            "blueman-rs: Edifier did not answer the status query",
        ], stderr
        process = None
        print(MODEL + " PASS: applet lifecycle, pairing/OBEX, BLE controls and levels, battery/firmware, sleep timer, optional idle-off, expected power-off disconnect, readback and recovery, on-demand BLE connect/disconnect; no idle BLE polling")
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
