#!/usr/bin/python3
import json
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
BLE_PAIRING = "--ble-pairing" in sys.argv
ANCS = "--ancs" in sys.argv or BLE_PAIRING
MPRIS_MULTI = "--mpris-multi" in sys.argv
AMS = "--ams" in sys.argv or MPRIS_MULTI or BLE_PAIRING
SEND_FILES_MENU = "--send-files-menu" in sys.argv
CLIPBOARD_UUID = "e53ec5af-85f2-4c73-b037-a6c82d34fda7"
MOUSE_UUID = "f65d08a0-c5bf-4384-8a01-b9cd35bbc6b2"
LIFECYCLE = "--lifecycle" in sys.argv
NAP = "--nap" in sys.argv
AUTO_RECEIVE = "--airdrop-auto" in sys.argv or "--airdrop-auto-unavailable" in sys.argv
AIRDROP = "--airdrop" in sys.argv or AUTO_RECEIVE
ADV_MONITOR_MANAGER = "org.bluez.AdvertisementMonitorManager1"
ADV_MONITOR = "org.bluez.AdvertisementMonitor1"
air_monitor = {}
ADVERTISING = "org.bluez.LEAdvertisingManager1"
ADVERTISEMENT = "org.bluez.LEAdvertisement1"
air_adverts = {}
air_attempts = []
air_control = {"hold": False, "held": [], "fail": False}
PROXIMITY_REASONS = "--proximity-lock-reasons" in sys.argv
PROXIMITY_LOCK = "--proximity-lock" in sys.argv or PROXIMITY_REASONS
AUTOCONNECT_PHONE = "--autoconnect-phone" in sys.argv or PROXIMITY_LOCK
AUTOCONNECT_RETRY = "--autoconnect-retry" in sys.argv
AUTOCONNECT = "--autoconnect" in sys.argv or AUTOCONNECT_RETRY or AUTOCONNECT_PHONE
CONNECTIONS = "--connections" in sys.argv
connection_ops = []
phone_adverts = {}
pair_control = {'calls':[], 'held':[], 'cancelled':0, 'busy':False}
presence_control = {'fail':False,'hold':False,'held':[],'registrations':[],'unregistered':[],'intervals':{},'names':{}}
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
nap = {"active": {}, "servers": {}, "profiles": [], "next": 0, "seeds": {}, "devices": {}, "seed_next": 0,
       "hold_seed": False, "held_seed": [],
       "hold_activation": False, "hold_register": False, "held_activation": [], "held_register": [],
       "activating": False, "fail_get": False, "fail_activation": False, "fail_register": False, "fail_unregister": False}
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
if PROXIMITY_LOCK:
    os.environ["XDG_CONFIG_HOME"] = str(root_path / "config")
if SEND_FILES_MENU:
    sender_bin = root_path / "bin"
    sender_bin.mkdir()
    sender_args = root_path / "sender-args.json"
    sender_stub = sender_bin / "blueman-sendto"
    sender_stub.write_text("#!/usr/bin/python3\nimport json, pathlib, sys\n"
        + f"pathlib.Path({str(sender_args)!r}).write_text(json.dumps(sys.argv[1:]))\n")
    sender_stub.chmod(0o755)
    os.environ["PATH"] = str(sender_bin) + os.pathsep + os.environ["PATH"]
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
if LIFECYCLE or AUTOCONNECT or CONNECTIONS or SEND_FILES_MENU or AMS or ANCS or NAP or AIRDROP:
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
    auto_services=[('01:23:45:67:89:B0','00000000-0000-0000-0000-000000000000')]
    if AUTOCONNECT_PHONE:
        auto_services=[('01:23:45:67:89:AE','00000000-0000-0000-0000-000000000000'),
                       ('01:23:45:67:89:AB','00000000-0000-0000-0000-000000000000')]
    extra_settings += f"[org.blueman.plugins.autoconnect]\ninterval=30\nservices={auto_services!r}\n"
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
        "Connected": v("b", True), "Trusted": v("b", True), "Class": v("u", 0x580), "UUIDs": v("as", []), "Adapter": v("o", ADAPTER)},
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


RADIO_PATH='/org/blueman/AirDropRadio'
RADIO_INTERFACE='org.blueman.AirDropRadio.Radio1'
radio_calls=[]
if AIRDROP:
    objects[RADIO_PATH]={RADIO_INTERFACE:{'State':v('s','idle'), 'Lease':v('t',0)}}
    objects[ADAPTER][ADVERTISING] = {"SupportedInstances": v("y", 12), "ActiveInstances": v("y", 0)}
    if AUTO_RECEIVE:
        objects[ADAPTER][ADV_MONITOR_MANAGER] = {"SupportedMonitorTypes": v("as", ["or_patterns"])}
        objects[ADAPTER]["org.bluez.Adapter1"]["Alias"] = v("s", "Pilot ThinkPad")


if SEND_FILES_MENU:
    SECOND_ADAPTER = "/org/bluez/hci1"
    SECOND_PHONE = SECOND_ADAPTER + "/dev_01_23_45_67_89_B1"
    objects[SECOND_ADAPTER] = {"org.bluez.Adapter1": {
        "Address": v("s", "AA:BB:CC:DD:EE:00"), "Powered": v("b", True)}}
    objects[SECOND_PHONE] = {"org.bluez.Device1": {
        "Address": v("s", "01:23:45:67:89:B1"), "Alias": v("s", "File phone"),
        "Icon": v("s", "phone"), "Connected": v("b", True), "Adapter": v("o", SECOND_ADAPTER),
        "UUIDs": v("as", ["00001105-0000-1000-8000-00805F9B34FB"])},
        "org.bluez.Bearer.BREDR1": {"Bonded": v("b", True), "Connected": v("b", False)}}

ble_link = {"gatt": False, "classic": False, "connects": 0, "scan_owner": None, "scan_stops": 0, "connect_failure": False, "busy": 1 if "--ble-busy" in sys.argv else 0, "held": False}

if AMS:
    AMS_SERVICE = DEVICE + "/service1000"
    AMS_REMOTE = AMS_SERVICE + "/char1001"
    AMS_UPDATE = AMS_SERVICE + "/char1002"
    ams_writes, ams_stops = [], []
    ams_feedback = {"enabled": False, "volume": .4, "repeat": 0, "shuffle": 0}
    ams_fail = {"notify": False, "hold": False, "held": False}
    objects[DEVICE]["org.bluez.Device1"].update(ServicesResolved=v("b", False))
    objects[AMS_SERVICE] = {"org.bluez.GattService1": {"Device": v("o", DEVICE), "UUID": v("s", "89d3502b-0f36-433a-8ef4-c502ad55f8dc")}}
    for path, uuid in [(AMS_REMOTE, "9b3c81d8-57b1-4a8a-b8df-0e56f7ca51c2"), (AMS_UPDATE, "2f7cabce-808d-411f-9a0c-bb92ba96c102")]:
        objects[path] = {GATT: {"Service": v("o", AMS_SERVICE), "UUID": v("s", uuid), "Flags": v("as", ["write", "notify"]), "Value": v("ay", []), "Notifying": v("b", False)}}


if AMS:
    ams_remotes = {AMS_REMOTE}
    ams_updates = {AMS_UPDATE}
    if MPRIS_MULTI:
        OTHER_AMS_PHONE = ADAPTER + "/dev_01_23_45_67_89_B2"
        OTHER_AMS_SERVICE = OTHER_AMS_PHONE + "/service1000"
        OTHER_AMS_REMOTE = OTHER_AMS_SERVICE + "/char1001"
        OTHER_AMS_UPDATE = OTHER_AMS_SERVICE + "/char1002"
        objects[OTHER_AMS_PHONE] = {"org.bluez.Device1": {"Address":v("s","01:23:45:67:89:B2"),"Alias":v("s","Other phone"),"Connected":v("b",True),"Trusted":v("b",True),"Adapter":v("o",ADAPTER),"ServicesResolved":v("b",True)}}
        objects[OTHER_AMS_SERVICE] = {"org.bluez.GattService1": {"Device":v("o",OTHER_AMS_PHONE),"UUID":v("s","89d3502b-0f36-433a-8ef4-c502ad55f8dc")}}
        for path,template in [(OTHER_AMS_REMOTE,AMS_REMOTE),(OTHER_AMS_UPDATE,AMS_UPDATE)]:
            objects[path] = {GATT:dict(objects[template][GATT],Service=v("o",OTHER_AMS_SERVICE))}
        ams_remotes.add(OTHER_AMS_REMOTE)
        ams_updates.add(OTHER_AMS_UPDATE)


if ANCS:
    ANCS_SERVICE = DEVICE + "/service2000"
    ANCS_SOURCE = ANCS_SERVICE + "/char2001"
    ANCS_DATA = ANCS_SERVICE + "/char2002"
    ANCS_CONTROL = ANCS_SERVICE + "/char2003"
    ancs = {"fail": True, "hold": False, "held": False, "drop": False, "bad": False, "requests": [], "subscriptions": [], "notify_hold": False, "notify_held": False, "actions": [], "labels": ("Open", "Dismiss"), "requested_labels": {}}
    objects[DEVICE]["org.bluez.Device1"].update(ServicesResolved=v("b", False), UUIDs=v("as", ["7905f431-b5ce-4e99-a40f-4b1e122d00d0"]))
    objects[ANCS_SERVICE] = {"org.bluez.GattService1": {"Device": v("o", DEVICE), "UUID": v("s", "7905f431-b5ce-4e99-a40f-4b1e122d00d0")}}
    for path, uuid, flags in [(ANCS_SOURCE, "9fbf120d-6301-42d9-8c58-25e699a21dbd", ["notify"]), (ANCS_DATA, "22eac6e9-24d6-4bb5-be44-b36ace7c7bfb", ["notify"]), (ANCS_CONTROL, "69d1d8f3-45e1-49a8-9821-9bbdfdaad9d9", ["write"])]:
        objects[path] = {GATT: {"Service": v("o", ANCS_SERVICE), "UUID": v("s", uuid), "Flags": v("as", flags), "Value": v("ay", []), "Notifying": v("b", False)}}

    def ancs_event(kind, uid, flags=0):
        prop_set(None, None, ANCS_SOURCE, GATT, "Value", v("ay", [kind, flags, 6, 1] + list(uid.to_bytes(4, "little"))))

    def ancs_reply(uid, title="Hello", message="Message <b>literal</b> 👋"):
        data = bytes([0]) + uid.to_bytes(4, "little")
        attributes=[(0,"com.example.mail"),(1,title),(2,"Subtitle"),(3,message)]
        attributes += [(id,ancs["labels"][id-6]) for id in ancs["requested_labels"].get(uid,[])]
        for attribute, text in attributes:
            raw = text.encode()
            data += bytes([attribute]) + len(raw).to_bytes(2,"little") + raw
        for i in range(0, len(data), 2):
            prop_set(None, None, ANCS_DATA, GATT, "Value", v("ay", list(data[i:i+2])))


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


if AUTOCONNECT_PHONE or BLE_PAIRING:
    objects[ADAPTER][ADVERTISING] = {'SupportedInstances':v('y',12), 'ActiveInstances':v('y',0)}
if AUTOCONNECT_PHONE:
    objects[ADAPTER]['org.bluez.Adapter1']['Alias']=v('s','Pilot ThinkPad')
    objects[RECENT]['org.bluez.Device1'].update({'Name':v('s','Pilot iPhone'),'Icon':v('s','phone'),'Paired':v('b',True),'Trusted':v('b',True),'RSSI':v('n',-50)})
    objects[M650]['org.bluez.Device1'].update(Paired=v('b',True), UUIDs=v('as',['00001812-0000-1000-8000-00805f9b34fb']))
    objects[DEVICE]['org.bluez.Device1']['Paired']=v('b',True)

if BLE_PAIRING:
    objects[ADAPTER]['org.bluez.Adapter1'].update(Pairable=v('b',True), Alias=v('s','Pairing host'))
    objects[DEVICE]['org.bluez.Device1'].update(Name=v('s','ANCS-capable device'), Connected=v('b',False),
        Paired=v('b',False), Bonded=v('b',False), Trusted=v('b',False), AddressType=v('s','public'))
    objects[HEADPHONE]['org.bluez.Device1']['UUIDs']=v('as',['7905f431-b5ce-4e99-a40f-4b1e122d00d0'])
    ancs['fail']=False

LOGIN = 'org.freedesktop.login1'
LOGIN_PATH = '/org/freedesktop/login1'
LOGIN_SESSION = LOGIN_PATH + '/session/test'
LOGIN_USER = LOGIN_PATH + '/user/test'
PHONE_BEARERS = ['org.bluez.Bearer.LE1', 'org.bluez.Bearer.BREDR1']
desktop = {'calls': []}
if PROXIMITY_LOCK:
    objects[RECENT]['org.bluez.Device1']['Bonded'] = v('b', True)
    if PROXIMITY_REASONS:
        for bearer in PHONE_BEARERS:
            objects[RECENT][bearer] = {'Connected': v('b', False)}
    objects[LOGIN_PATH] = {LOGIN + '.Manager': {'PreparingForSleep': v('b', False)}}
    objects[LOGIN_USER] = {LOGIN + '.User': {'Display': v('(so)', ('test', LOGIN_SESSION))}}
    objects[LOGIN_SESSION] = {LOGIN + '.Session': {
        'LockedHint': v('b', False), 'Active': v('b', True), 'Remote': v('b', False), 'Type': v('s', 'wayland')}}

def session_locked(locked):
    prop_set(None, None, LOGIN_SESSION, LOGIN + '.Session', 'LockedHint', v('b', locked))

def method(connection, sender, path, interface, member, parameters, invocation):
    args = parameters.unpack()
    calls.append((member, args))
    if interface == "org.bluez.ProfileManager1" and member == "RegisterProfile":
        profile_path, uuid, options = args
        expected = {
            CLIPBOARD_UUID: ("/org/blueman/Applet/Clipboard", "0xd0b9"),
            MOUSE_UUID: ("/org/blueman/Applet/MouseShare", "0xd0bb"),
        }
        assert profile_path == expected[uuid][0]
        assert options["Role"] == "server" and "PSM" not in options
        record = ET.fromstring(options["ServiceRecord"])
        assert record.find("./attribute[@id='0x0001']/sequence/uuid").get("value") == uuid
        psm = record.find("./attribute[@id='0x0004']/sequence/sequence/uint16")
        assert psm.get("value") == expected[uuid][1]
        invocation.return_value(v("()", ()))
        return
    if interface == "org.bluez.ProfileManager1" and member == "UnregisterProfile":
        invocation.return_value(v("()", ()))
        return
    if PROXIMITY_LOCK and path in (LOGIN_PATH, LOGIN_SESSION):
        if member == 'GetUser':
            assert args == (os.geteuid(),), args
            invocation.return_value(v('(o)', (LOGIN_USER,)))
        else:
            assert member in ('Lock', 'Unlock'), member
            desktop['calls'].append(member)
            session_locked(member == 'Lock')
            invocation.return_value(v('()', ()))
        return

    if member == "RegisterStatusNotifierItem":
        tray_registrations.append((sender, args[0]))
    if (AUTOCONNECT_PHONE or BLE_PAIRING) and interface == ADVERTISING:
        root=args[0]
        if member=='UnregisterAdvertisement':
            presence_control['unregistered'].append(root)
            phone_adverts.pop(root,None)
            invocation.return_value(v('()',()))
            return
        assert member=='RegisterAdvertisement',member
        props=call(sender,root,'org.freedesktop.DBus.Properties','GetAll','(s)',(ADVERTISEMENT,))[0]
        name=props.pop('LocalName')
        if presence_control['fail'] and (not BLE_PAIRING or name.endswith(' BLE')):
            presence_control['fail']=False
            invocation.return_dbus_error('org.bluez.Error.NotPermitted','No advertising slots')
            return
        if BLE_PAIRING:
            assert name in ('Pairing host', 'Pairing host BLE', 'User chosen name'), name
        else:
            assert name == 'Pilot ThinkPad', name
        presence_control['names'][root]=name
        interval=props['MinInterval']
        assert interval in (20,760),props
        presence_control['intervals'][root]=interval
        assert props=={'Type':'peripheral', 'SolicitUUIDs':['7905f431-b5ce-4e99-a40f-4b1e122d00d0'],
                      'Discoverable':True, 'MinInterval':interval, 'MaxInterval':interval, 'Includes':['tx-power']},props
        presence_control['registrations'].append(root)
        phone_adverts[root]=(sender,root)
        if presence_control['hold'] and (not BLE_PAIRING or name.endswith(' BLE')): presence_control['held'].append(invocation)
        else: invocation.return_value(v('()',()))
        return
    if interface == 'org.freedesktop.systemd1.Manager' and member == 'StopUnit':
        assert args == ('airdrop-radio.service','replace'), args
        radio_calls.append('service-stop')
        call('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','ReleaseName','(s)',('org.blueman.AirDropRadio',))
        invocation.return_value(v('(o)',('/org/freedesktop/systemd1/job/1',)))
        return
    if interface == RADIO_INTERFACE:
        if member=='ProbeMode':
            report={'station':'lo','mode':args[0],'status':'tested','hardware':True,'card':{'go_beside_station':True},'missing':[]}
            if '--airdrop-auto-unavailable' in sys.argv and args[0]=='concurrent':
                report['missing']=[{'say':'Concurrent mode unavailable'}]
            invocation.return_value(v('(s)',(json.dumps(report),)))
        elif member=='AcquireMode':
            radio_calls.append('acquire')
            objects[RADIO_PATH][RADIO_INTERFACE].update(State=v('s','up'),Lease=v('t',1))
            link={'interface':v('s','lo'),'index':v('u',1),'address':v('s','fe80::1')}
            invocation.return_value(v('(ta{sv})',(1,link)))
        elif member=='ShutdownIfIdle':
            if objects[RADIO_PATH][RADIO_INTERFACE]['State'].unpack()=='idle':
                radio_calls.append('service-stop')
            invocation.return_value(v('()',()))
        elif member=='Release':
            radio_calls.append('release')
            objects[RADIO_PATH][RADIO_INTERFACE].update(State=v('s','idle'),Lease=v('t',0))
            invocation.return_value(v('()',()))
        return
    if interface == ADV_MONITOR_MANAGER:
        root = args[0]
        if member == "RegisterMonitor":
            managed = call(sender,root,"org.freedesktop.DBus.ObjectManager","GetManagedObjects")[0]
            assert len(managed) == 1, managed
            path, interfaces = next(iter(managed.items()))
            assert interfaces[ADV_MONITOR] == {"Type":"or_patterns","Patterns":[(0,255,[76,0,5,18])]}, interfaces
            call(sender,path,ADV_MONITOR,"Activate")
            air_monitor.update(owner=sender, path=path, root=root)
        elif member == "UnregisterMonitor" and air_monitor.get("root") == root:
            air_monitor.clear()
        invocation.return_value(v("()",()))
        return
    if interface == ADVERTISING:
        key = (sender, args[0])
        if member == "RegisterAdvertisement":
            props = call(sender, args[0], "org.freedesktop.DBus.Properties", "GetAll", "(s)", (ADVERTISEMENT,))[0]
            air_attempts.append((key, props))
            assert props["Type"] == "peripheral"
            assert props["MinInterval"] == props["MaxInterval"] == 100
            assert props["Timeout"] == 60
            data = bytes(props["ManufacturerData"][0x004c])
            assert len(data) == 20 and data[:3] == bytes([5, 18, 0x40])
            assert data[6:10] == bytes(4) and data[10:] == bytes([3]) + bytes(9)
            assert set(props) == {"Type", "ManufacturerData", "MinInterval", "MaxInterval", "Timeout"}
            if air_control["fail"]:
                air_control["fail"] = False
                invocation.return_dbus_error("org.bluez.Error.NotPermitted", "advertising slots full")
                return
            def finish():
                air_adverts[key] = props
                invocation.return_value(v("()", ()))
                return False
            if air_control["hold"]:
                air_control["held"].append(finish)
            else:
                finish()
        elif member == "UnregisterAdvertisement":
            if key not in air_adverts:
                invocation.return_dbus_error("org.bluez.Error.DoesNotExist", "advertisement gone")
            else:
                air_adverts.pop(key)
                invocation.return_value(v("()", ()))
        return
    if (NAP or LIFECYCLE) and interface == "org.bluez.NetworkServer1":
        if member == "Register":
            assert args[0] == "nap" and args[1].startswith("btpan"), args
            assert len(nap["active"]) == 1, nap
            active = next(iter(nap["active"]))
            assert objects[active][NM + ".Connection.Active"]["State"].unpack() == 2, "NAP advertised before IP sharing was ready"
            if nap["fail_register"]:
                nap["fail_register"] = False
                invocation.return_dbus_error("org.bluez.Error.Failed", "test NAP registration failure")
                return
            def finish_registration():
                assert path not in nap["servers"], "duplicate NAP registration"
                nap["servers"][path] = (sender,args[1])
                invocation.return_value(v("()",()))
                return False
            if nap["hold_register"]:
                nap["hold_register"] = False
                nap["held_register"].append(finish_registration)
                return
            finish_registration()
        else:
            assert member == "Unregister" and args == ("nap",), (member,args)
            if nap["fail_unregister"]:
                nap["fail_unregister"] = False
                invocation.return_dbus_error("org.bluez.Error.Failed", "test NAP unregister failure")
                return
            nap["servers"].pop(path,None)
            invocation.return_value(v("()",()))
        return
    if member == "AddConnectionUnsaved":
        settings = args[0]
        assert settings["connection"]["type"] == "bridge" and not settings["connection"]["autoconnect"]
        assert settings["ipv4"]["method"] == settings["ipv6"]["method"] == "disabled"
        nap["seed_next"] += 1
        profile = NM_PATH + "/Settings/Seed" + str(nap["seed_next"])
        device = NM_PATH + "/Devices/Seed" + str(nap["seed_next"])
        interface_name = settings["connection"]["interface-name"]
        nap["seeds"][profile] = device
        nap["devices"][device] = {"interface":interface_name,"active":None}
        objects[device] = {NM + ".Device":{"Interface":v("s",interface_name),"DeviceType":v("u",13),"Real":v("b",False)}}
        register(device,NM + ".Device",'<property name="Interface" type="s" access="read"/><property name="DeviceType" type="u" access="read"/><property name="Real" type="b" access="read"/>')
        register(profile,NM + ".Settings.Connection",m("Delete"))
        def finish_seed():
            invocation.return_value(v("(o)",(profile,)))
            return False
        if nap["hold_seed"]:
            nap["hold_seed"] = False
            nap["held_seed"].append(finish_seed)
        else: finish_seed()
        return
    if member == "Delete" and path in nap["seeds"]:
        device = nap["seeds"].pop(path)
        if nap["devices"][device]["active"] is None: nap["devices"].pop(device)
        invocation.return_value(v("()",()))
        return
    if member == "GetAllDevices":
        invocation.return_value(v("(ao)",([NM_DEVICE]+list(nap["devices"]),)))
        return
    if member == "AddAndActivateConnection2":
        settings,device,specific,options = args
        assert specific == "/", args
        if device not in nap["devices"] or nap["devices"][device]["interface"] != settings["connection"]["interface-name"]:
            invocation.return_dbus_error("org.freedesktop.NetworkManager.UnknownDevice", "Failed to find a compatible device for this connection")
            return
        assert options == {"persist":"volatile","bind-activation":"dbus-client"}, options
        assert settings["connection"]["type"] == "bridge"
        assert not settings["connection"]["autoconnect"]
        assert settings["ipv4"] == {"method":"shared","never-default":True,"may-fail":False}, settings
        assert settings["ipv6"]["method"] == "disabled" and not settings["bridge"]["stp"]
        if nap["fail_activation"]:
            nap["fail_activation"] = False
            invocation.return_dbus_error("org.freedesktop.NetworkManager.PermissionDenied", "test sharing denied")
            return
        assert not nap["active"], "overlapping bridge activation"
        nap["next"] += 1
        active = NM_PATH + "/ActiveConnection/Sharing" + str(nap["next"])
        objects[active] = {NM + ".Connection.Active": {"State":v("u",1 if nap["activating"] else 2)}}
        register(active,NM + ".Connection.Active",'<property name="State" type="u" access="readwrite"/>')
        nap["active"][active] = sender
        nap["devices"][device]["active"] = active
        nap["profiles"].append(settings)
        def finish_activation():
            invocation.return_value(v("(ooa{sv})",(NM_PATH + "/Settings/Sharing" + str(nap["next"]),active,{})))
            return False
        if nap["hold_activation"]:
            nap["hold_activation"] = False
            nap["held_activation"].append(finish_activation)
        else: finish_activation()
        return
    if member == "DeactivateConnection" and args[0] in nap["active"]:
        assert not nap["servers"], "bridge removed before its NAP servers"
        nap["active"].pop(args[0])
        for device,info in list(nap["devices"].items()):
            if info["active"] == args[0]:
                info["active"] = None
                if device not in nap["seeds"].values(): nap["devices"].pop(device)
        prop_set(None,None,args[0],NM + ".Connection.Active","State",v("u",4))
        invocation.return_value(v("()",()))
        return
    if (AUTOCONNECT_RETRY or AUTOCONNECT_PHONE) and path == RECENT and member == "Connect":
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
    if BLE_PAIRING and path == DEVICE and member == 'Pair':
        pair_control['calls'].append(path)
        if pair_control['busy']:
            invocation.return_dbus_error('org.bluez.Error.InProgress','Another caller is pairing')
        else: pair_control['held'].append(invocation)
        return
    if BLE_PAIRING and path == DEVICE and member == 'CancelPairing':
        pair_control['cancelled']+=1
        for pending in pair_control['held']: pending.return_dbus_error('org.bluez.Error.Canceled','Pairing cancelled')
        pair_control['held'].clear()
        invocation.return_value(v('()',()))
        return
    if ANCS and path in (ANCS_SOURCE, ANCS_DATA, ANCS_CONTROL) and interface == GATT:
        if member == "StartNotify":
            if not ble_link["gatt"]:
                invocation.return_value(v("()", ()))
                return
            if ancs["fail"]:
                invocation.return_dbus_error("org.bluez.Error.NotAuthorized", "Notification sharing denied")
                return
            ancs["subscriptions"].append(path)
            prop_set(None, None, path, GATT, "Notifying", v("b", True))
        elif member == "StopNotify":
            prop_set(None, None, path, GATT, "Notifying", v("b", False))
        elif member == "WriteValue":
            data = bytes(args[0])
            if data[0] == 2:
                assert len(data)==6 and data[5] in (0,1),data
                assert args[1]=={'type':'request'},args
                ancs["actions"].append((int.from_bytes(data[1:5],"little"),data[5]))
                invocation.return_value(v('()',()))
                return
            assert data[0] == 0 and data[5:15] == bytes([0,1,0,1,2,0,1,3,0,8]), data
            assert list(data[15:]) in ([],[6],[7],[6,7]),data
            ancs["requested_labels"][int.from_bytes(data[1:5],"little")]=list(data[15:])
            assert objects[ANCS_DATA][GATT]["Notifying"].unpack()
            uid = int.from_bytes(data[1:5],"little")
            ancs["requests"].append(uid)
            if ancs["drop"]:
                invocation.return_value(v("()", ()))
                return
            if ancs["hold"]:
                ancs["held"] = True
                def reply_later():
                    ancs_reply(uid)
                    return False
                GLib.timeout_add(300, reply_later)
            elif ancs["bad"]:
                prop_set(None, None, ANCS_DATA, GATT, "Value", v("ay", [0] + list(uid.to_bytes(4,"little")) + [0,255,255]))
            else:
                ancs_reply(uid, title=f"Notice {uid}")
        invocation.return_value(v("()", ()))
        return
    if (AMS or ANCS) and path == ADAPTER and member in ("SetDiscoveryFilter", "StartDiscovery", "StopDiscovery"):
        if member == "SetDiscoveryFilter":
            assert args[0] == {"Transport": "le"}, args
        elif member == "StartDiscovery":
            assert ble_link["scan_owner"] is None, "overlapping discovery lease"
            ble_link["scan_owner"] = sender
        else:
            assert ble_link["scan_owner"] == sender, "discovery stopped by another client"
            ble_link["scan_owner"] = None
            ble_link["scan_stops"] += 1
        invocation.return_value(v("()", ()))
        return
    if (AMS or ANCS) and member == "Connect" and path == DEVICE:
        assert ble_link["scan_owner"] and ble_link["scan_owner"] != sender, "missing isolated LE discovery"
        ble_link["connects"] += 1
        if ble_link["connect_failure"]:
            invocation.return_dbus_error("org.bluez.Error.Failed", "le-connection-abort-by-local")
        elif ble_link["busy"]:
            ble_link["busy"] -= 1
            invocation.return_dbus_error("org.bluez.Error.InProgress", "already connecting")
        else:
            def finish_bearer():
                if not ble_link["classic"] or "--ble-unavailable" in sys.argv:
                    ble_link["classic"] = True
                    prop_set(None,None,DEVICE,"org.bluez.Device1","ServicesResolved",v("b",True))
                else:
                    ble_link["gatt"] = True
                    if "--ble-no-cache" in sys.argv:
                        for child, interfaces in objects.items():
                            if child.startswith(ANCS_SERVICE):
                                bus.emit_signal(None,"/","org.freedesktop.DBus.ObjectManager","InterfacesAdded",v("(oa{sa{sv}})",(child,interfaces)))
                invocation.return_value(v("()", ()))
                return False
            if "--ble-cancel" in sys.argv:
                ble_link["held"] = True
                GLib.timeout_add(1000, finish_bearer)
            else:
                finish_bearer()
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
    if AMS and path in (ams_remotes | ams_updates) and interface == GATT:
        if member == "StartNotify":
            if path.startswith(DEVICE + "/") and not ble_link["gatt"]:
                invocation.return_value(v("()", ()))
                return
            if ams_fail["hold"]:
                ams_fail["hold"] = False
                ams_fail["held"] = True
                def finish_ams_notify():
                    prop_set(None, None, path, GATT, "Notifying", v("b", True))
                    invocation.return_value(v("()", ()))
                    return False
                GLib.timeout_add(400, finish_ams_notify)
                return
            if ams_fail["notify"]:
                ams_fail["notify"] = False
                invocation.return_dbus_error("org.bluez.Error.NotAuthorized", "test authorization failure")
                return
            prop_set(None, None, path, GATT, "Notifying", v("b", True))
            if path in ams_remotes:
                prop_set(None, None, path, GATT, "Value", v("ay", [0, 1, 3, 255]))
        elif member == "StopNotify":
            ams_stops.append(path)
            prop_set(None, None, path, GATT, "Notifying", v("b", False))
        elif member == "WriteValue":
            if path.startswith(DEVICE + "/") and not ble_link["gatt"]:
                invocation.return_dbus_error("org.bluez.Error.Failed", "Not connected")
                return
            ams_writes.append((path, bytes(args[0])))
            assert args[1]["type"] == "request", args
            if path in ams_updates:
                assert objects[path][GATT]["Notifying"].unpack()
                prop_set(None, None, path, GATT, "Value", v("ay", [2, 2, 0] + list(b"Test track" if path == AMS_UPDATE else b"Other track")))
            elif path == AMS_REMOTE and ams_feedback["enabled"]:
                command = args[0][0]
                if command in (5, 6, 7, 8):
                    if command in (5, 6):
                        key = "volume"
                        ams_feedback[key] = round(max(0, min(1, ams_feedback[key] + (.1 if command == 5 else -.1))), 2)
                        entity, attr = 0, 2
                    else:
                        key = "repeat" if command == 7 else "shuffle"
                        # Deliberately cycle in a different order from the numeric enum.
                        ams_feedback[key] = (ams_feedback[key] + 2) % 3
                        entity, attr = 1, 3 if command == 7 else 2
                    text = str(ams_feedback[key]).encode()
                    def feedback():
                        prop_set(None,None,AMS_UPDATE,GATT,"Value",v("ay",[entity,attr,0]+list(text)))
                        return False
                    GLib.timeout_add(40, feedback)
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
        result = v("(a{oa{sa{sv}}})", ({path: interfaces for path, interfaces in objects.items() if path.startswith("/org/bluez/hci") and not ("--ble-no-cache" in sys.argv and not ble_link["gatt"] and path.startswith(ANCS_SERVICE))},))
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
        if ANCS and ancs["notify_hold"]:
            ancs["notify_held"] = True
            def delayed_notify():
                invocation.return_value(v("(u)", (notification_id,)))
                return False
            GLib.timeout_add(300, delayed_notify)
            return
        result = v("(u)", (notification_id,))
    elif member == "ShowItems":
        result = v("()", ())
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
    if NAP and interface == NM + ".Connection.Active" and path in nap["active"] and nap["fail_get"]:
        nap["fail_get"] = False
        snapshot = objects[path][interface][prop]
        prop_set(connection,sender,path,interface,"State",v("u",4))
        return snapshot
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
if AUTOCONNECT_PHONE:
    assert call('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','RequestName','(su)',('org.freedesktop.login1',0))[0]==1
if AIRDROP:
    assert call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", "(su)", ("org.freedesktop.FileManager1", 0))[0] == 1
    register("/org/freedesktop/FileManager1", "org.freedesktop.FileManager1", m("ShowItems", ["as", "s"]))
if LIFECYCLE:
    watcher = "org.kde.StatusNotifierWatcher"
    assert call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
        "RequestName", "(su)", (watcher, 0))[0] == 1
    register("/StatusNotifierWatcher", watcher, m("RegisterStatusNotifierItem", ["s"]))
register("/", "org.freedesktop.DBus.ObjectManager", m("GetManagedObjects", outputs=["a{oa{sa{sv}}}"]))
register("/org/bluez", "org.bluez.AgentManager1", m("RegisterAgent", ["o", "s"]) + m("RequestDefaultAgent", ["o"]) + m("UnregisterAgent", ["o"]))
register("/org/bluez", "org.bluez.ProfileManager1",
         m("RegisterProfile", ["o", "s", "a{sv}"]) + m("UnregisterProfile", ["o"]))
register("/org/bluez/obex", "org.bluez.obex.AgentManager1", m("RegisterAgent", ["o"]) + m("UnregisterAgent", ["o"]))
register("/org/freedesktop/Notifications", "org.freedesktop.Notifications", m("Notify", ["s", "u", "s", "s", "s", "as", "a{sv}", "i"], ["u"]) + m("CloseNotification", ["u"]))
register("/org/blueman/mechanism", "org.blueman.Mechanism", m("SetRfkillState", ["b"])
    + m("ReloadNetwork") + m("OpenRFCOMM", ["d"]) + m("CloseRFCOMM", ["d"]))
register(NM_PATH, NM, m("GetDeviceByIpIface", ["s"], ["o"]) + m("ActivateConnection", ["o", "o", "o"], ["o"]) + m("DeactivateConnection", ["o"]) + m("GetAllDevices",outputs=["ao"])
    + m("AddAndActivateConnection2",["a{sa{sv}}","o","o","a{sv}"],["o","o","a{sv}"]))
register(NM_PATH + "/Settings", NM + ".Settings", m("ListConnections", outputs=["ao"]) + m("AddConnection", ["a{sa{sv}}"], ["o"])
    + m("AddConnectionUnsaved",["a{sa{sv}}"],["o"]))
register('/org/freedesktop/systemd1', 'org.freedesktop.systemd1.Manager', m('StopUnit',['s','s'],['o']))
for path, interfaces in objects.items():
    for interface, props in interfaces.items():
        body = "".join(f'<property name="{name}" type="{value.get_type_string()}" access="readwrite"/>' for name, value in props.items())
        if PROXIMITY_LOCK and path == LOGIN_PATH:
            body += m('GetUser', ['u'], ['o'])
        if PROXIMITY_LOCK and path == LOGIN_SESSION:
            body += m('Lock') + m('Unlock')
        if (AMS or ANCS) and interface == "org.bluez.Adapter1":
            body += m("SetDiscoveryFilter", ["a{sv}"]) + m("StartDiscovery") + m("StopDiscovery")
        if interface == "org.bluez.Device1":
            body += m("Connect") + m("Disconnect") + m("ConnectProfile", ["s"]) + m("DisconnectProfile", ["s"]) + m("Pair") + m("CancelPairing")
        if PROXIMITY_REASONS and path == RECENT and interface in ('org.bluez.Device1', *PHONE_BEARERS):
            body += '<signal name="Disconnected"><arg type="s"/><arg type="s"/></signal>'
        if interface == GATT:
            body += m("StartNotify") + m("StopNotify") + m("WriteValue", ["ay", "a{sv}"])
        if interface == "org.bluez.NetworkServer1":
            body += m("Register", ["s", "s"]) + m("Unregister", ["s"])
        if interface == RADIO_INTERFACE:
            body += m("ProbeMode",["s"],["s"]) + m("AcquireMode",["u","s","s"],["t","a{sv}"]) + m("Release",["t"]) + m("ShutdownIfIdle")
        if interface == ADV_MONITOR_MANAGER:
            body += m("RegisterMonitor", ["o"]) + m("UnregisterMonitor", ["o"])
        if interface == ADVERTISING:
            body += m("RegisterAdvertisement", ["o", "a{sv}"]) + m("UnregisterAdvertisement", ["o"])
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
        if AIRDROP:
            objects[RECENT]["org.bluez.Device1"].update(Name=v("s","Nearby Linux"),Alias=v("s","Nearby Linux"),Icon=v("s","computer"),Paired=v("b",False),Connected=v("b",False))
        snapshot = subprocess.run([sys.argv[1], "--inspect"], capture_output=True, text=True, timeout=10)
        assert snapshot.returncode == 0, snapshot.stderr
        assert f"Adapters: {2 if SEND_FILES_MENU else 1}" in snapshot.stdout
        assert not profile_cache.exists(), "--inspect wrote profile cache"
        process = subprocess.Popen([sys.argv[1]], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        assert registered.wait(10), "pairing agent was not registered"
        assert (profile_cache / "current" / "index.bin").is_file(), "daemon did not compile profile database"
        assert obex_registered.wait(5), "OBEX agent was not registered"
        if AIRDROP:
            import ctypes, ctypes.util, json
            x = ctypes.CDLL(ctypes.util.find_library('X11'))
            xt = ctypes.CDLL(ctypes.util.find_library('Xtst'))
            x.XOpenDisplay.argtypes=[ctypes.c_char_p]; x.XOpenDisplay.restype=ctypes.c_void_p
            display=x.XOpenDisplay(None)
            assert display
            x.XDefaultRootWindow.argtypes=[ctypes.c_void_p]; x.XDefaultRootWindow.restype=ctypes.c_ulong
            x.XQueryTree.argtypes=[ctypes.c_void_p,ctypes.c_ulong,ctypes.POINTER(ctypes.c_ulong),ctypes.POINTER(ctypes.c_ulong),ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)),ctypes.POINTER(ctypes.c_uint)]
            x.XFetchName.argtypes=[ctypes.c_void_p,ctypes.c_ulong,ctypes.POINTER(ctypes.c_void_p)]
            x.XFree.argtypes=[ctypes.c_void_p]
            x.XSetInputFocus.argtypes=[ctypes.c_void_p,ctypes.c_ulong,ctypes.c_int,ctypes.c_ulong]
            x.XFlush.argtypes=[ctypes.c_void_p]
            x.XKeysymToKeycode.argtypes=[ctypes.c_void_p,ctypes.c_ulong]; x.XKeysymToKeycode.restype=ctypes.c_uint
            class Attributes(ctypes.Structure):
                _fields_=[(n,t) for n,t in [('x',ctypes.c_int),('y',ctypes.c_int),('width',ctypes.c_int),('height',ctypes.c_int),('border_width',ctypes.c_int),('depth',ctypes.c_int),('visual',ctypes.c_void_p),('root',ctypes.c_ulong),('class_',ctypes.c_int),('bit_gravity',ctypes.c_int),('win_gravity',ctypes.c_int),('backing_store',ctypes.c_int),('backing_planes',ctypes.c_ulong),('backing_pixel',ctypes.c_ulong),('save_under',ctypes.c_int),('colormap',ctypes.c_ulong),('map_installed',ctypes.c_int),('map_state',ctypes.c_int),('all_event_masks',ctypes.c_long),('your_event_mask',ctypes.c_long),('do_not_propagate_mask',ctypes.c_long),('override_redirect',ctypes.c_int),('screen',ctypes.c_void_p)]]
            x.XGetWindowAttributes.argtypes=[ctypes.c_void_p,ctypes.c_ulong,ctypes.POINTER(Attributes)]
            xt.XTestFakeKeyEvent.argtypes=[ctypes.c_void_p,ctypes.c_uint,ctypes.c_int,ctypes.c_ulong]
            def window(title):
                def find(w):
                    name=ctypes.c_void_p()
                    if x.XFetchName(display,w,ctypes.byref(name)) and name.value:
                        text=ctypes.string_at(name.value).decode(errors='replace'); x.XFree(name)
                        attrs=Attributes()
                        if text == title and x.XGetWindowAttributes(display,w,ctypes.byref(attrs)) and attrs.map_state==2: return w
                    root_w=ctypes.c_ulong(); parent=ctypes.c_ulong(); children=ctypes.POINTER(ctypes.c_ulong)(); count=ctypes.c_uint()
                    if x.XQueryTree(display,w,ctypes.byref(root_w),ctypes.byref(parent),ctypes.byref(children),ctypes.byref(count)):
                        ids=[children[i] for i in range(count.value)]
                        if children: x.XFree(children)
                        for child in ids:
                            found=find(child)
                            if found: return found
                return find(x.XDefaultRootWindow(display))
            def keys(*symbols):
                codes=[x.XKeysymToKeycode(display,s) for s in symbols]
                for code in codes: xt.XTestFakeKeyEvent(display,code,1,0)
                for code in reversed(codes): xt.XTestFakeKeyEvent(display,code,0,0)
                x.XFlush(display)
            def focus(title):
                wait(lambda: window(title), 'dialog missing: '+title)
                x.XSetInputFocus(display,window(title),2,0); x.XFlush(display); time.sleep(.1)
            def row():
                return next((r for r in call(NAME,PATH,NAME,'GetMenu')[0] if r.get('text')=='AirDrop mode'),None)
            def linux_row():
                return next((r for r in call(NAME,PATH,NAME,'GetMenu')[0] if r.get('text')=='Nearby Linux'), {})
            def linux_send():
                return next((i for i, c in enumerate(linux_row().get('submenu', []))
                             if c.get('text')=='Send _files via AirDrop…'), None)
            def toggle():
                r=row(); assert r and r['sensitive'],r
                call(NAME,PATH,NAME,'ActivateMenuItem','(ai)',([r['id']],))
            def noticed(title):
                return any(n[3] == title for n in notifications.values())
            call('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','RequestName','(su)',('org.blueman.AirDropRadio',0))
            wait(lambda: row() and row()['sensitive'], 'radio service availability missing')
            menu = call(NAME,PATH,NAME,'GetMenu')[0]
            assert not any(r.get('text')=='Send _files via AirDrop…' for r in menu)
            assert not any('Find AirDrop devices' in r.get('text', '') for r in menu)
            if '--airdrop-idle' in sys.argv:
                call('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','RequestName','(su)',('org.freedesktop.systemd1',0))
            assert linux_send() is None, 'unpaired Linux device had an AirDrop send action'
            prop_set(None, None, RECENT, 'org.bluez.Device1', 'Paired', v('b', True))
            assert linux_send() is None, 'Classic-only device had an AirDrop send action'
            bearer = 'org.bluez.Bearer.LE1'
            objects[RECENT][bearer] = {'Connected':v('b',False), 'Paired':v('b',True)}
            bus.emit_signal(None, '/', 'org.freedesktop.DBus.ObjectManager', 'InterfacesAdded',
                v('(oa{sa{sv}})', (RECENT, {bearer:objects[RECENT][bearer]})))
            assert linux_send() is None, 'disconnected LE device had an AirDrop send action'
            prop_set(None, None, RECENT, 'org.bluez.Device1', 'Connected', v('b', True))
            wait(lambda: linux_send() is not None, 'connected paired device lacked AirDrop send before discovery')
            def choose_files():
                call(NAME, PATH, NAME, 'ActivateMenuItem', '(ai)', ([linux_row()['id'], linux_send()],))
                focus('Send files via AirDrop')
            choose_files()
            keys(0xff1b)
            wait(lambda: not window('Send files via AirDrop'), 'file chooser did not cancel')
            assert not any(m == 'ProbeMode' for m, _ in calls), 'opening file chooser activated radio'
            prop_set(None, None, RECENT, 'org.bluez.Device1', 'Connected', v('b', False))
            wait(lambda: linux_send() is None, 'AirDrop send remained after Bluetooth disconnected')
            if AUTO_RECEIVE:
                prop_set(None, None, RECENT, 'org.bluez.Device1', 'Paired', v('b', False))
                wait(lambda: linux_send() is None, 'unpaired sender had a send action')
                wait(lambda: air_monitor, 'receive monitor missing')
                def detect(peer):
                    call(air_monitor['owner'], air_monitor['path'], ADV_MONITOR, 'DeviceFound', '(o)', (peer,))
                detect('/org/bluez/hci9/dev_00_00_00_00_00_01')
                prop_set(None, None, RECENT, 'org.bluez.Device1', 'Blocked', v('b', True))
                detect(RECENT)
                time.sleep(.2)
                assert not any(m == 'ProbeMode' for m, _ in calls), 'wrong adapter or blocked sender activated radio'
                detect(ADAPTER + '/dev_00_00_00_00_00_01')
                wait(lambda: noticed('AirDrop unavailable'), 'monitor match did not wake receiver before Device1 was cached')
                if '--airdrop-auto-unavailable' in sys.argv:
                    assert not window('Enable AirDrop?'), 'unsolicited advertisement opened exclusive Wi-Fi prompt'
                    assert 'acquire' not in radio_calls, radio_calls
            else:
                toggle()
                wait(lambda: noticed('AirDrop failed'), 'embedded receiver startup failure missing')
            wait(lambda: row()['toggle_state']==0, 'failed worker left mode active')
            if '--airdrop-auto-unavailable' not in sys.argv:
                assert 'release' in radio_calls, radio_calls
            if '--airdrop-idle' in sys.argv:
                wait(lambda: 'service-stop' in radio_calls, 'radio service did not stop after three minutes', timeout=190)
            process.terminate(); process.wait(timeout=10)
            _, stderr = process.communicate()
            assert any(line.startswith("AirDrop: Bluetooth companion ") for line in stderr.splitlines()), \
                'companion listener depended on cached trusted devices'
            assert all(line.startswith((
                "AWDL link is up", "Releasing the AWDL radio", "AirDrop: Bluetooth receive trigger active",
                "AirDrop: Bluetooth companion listening", "AirDrop: Bluetooth companion listener unavailable",
            )) for line in stderr.splitlines()), stderr
            process = None
            print('AirDrop PASS: applet-owned worker, radio lease release on receiver startup failure')
            return
        if NAP:
            def sharing_menu():
                return next(r for r in call(NAME,PATH,NAME,"GetMenu")[0] if r.get("text") == "Share Internet")
            def toggle():
                row = sharing_menu()
                call(NAME,PATH,NAME,"ActivateMenuItem","(ai)",([row["id"]],))
            def retry():
                if sharing_menu()["toggle_state"] == 1:
                    toggle()
                    wait(stopped,"sharing did not stop before retry")
                toggle()
            def active(): return len(nap["servers"]) == 1 and len(nap["active"]) == 1
            def stopped(): return not nap["servers"] and not nap["active"] and not nap["seeds"] and not nap["devices"]
            def failed(): return "Sharing failed:" in sharing_menu().get("tooltip", "")
            assert stopped() and not nap["profiles"]
            menu = call(NAME,PATH,NAME,"GetMenu")[0]
            index = next(i for i,row in enumerate(menu) if row.get("text") == "Share Internet")
            assert menu[index+1]["text"] == "_Local Services…", menu
            assert "submenu" not in sharing_menu()
            assert sharing_menu()["toggle_type"] == "checkmark"
            assert sharing_menu()["toggle_state"] == 0
            toggle()
            wait(active,"NAP sharing did not start")
            assert sharing_menu()["toggle_state"] == 1
            assert not nap["seeds"], "temporary bridge setup profile was retained"
            assert not any(member in ("ReloadNetwork","EnableNetwork") for member,_ in calls), "legacy network helper still used"
            # Powered adapters share one bridge and DHCP/NAT lifetime.
            other = "/org/bluez/hci1"
            objects[other] = {"org.bluez.Adapter1":{"Address":v("s","11:22:33:44:55:66"),"Powered":v("b",True)},"org.bluez.NetworkServer1":{}}
            register(other,"org.bluez.Adapter1",'<property name="Powered" type="b" access="readwrite"/><property name="Address" type="s" access="read"/>')
            register(other,"org.bluez.NetworkServer1",m("Register",["s","s"])+m("Unregister",["s"]))
            bus.emit_signal(None,"/","org.freedesktop.DBus.ObjectManager","InterfacesAdded",v("(oa{sa{sv}})",(other,objects[other])))
            wait(lambda:len(nap["servers"])==2,"second adapter was not registered")
            assert len(nap["profiles"]) == 1
            prop_set(None,None,ADAPTER,"org.bluez.Adapter1","Powered",v("b",False))
            wait(lambda:set(nap["servers"])=={other},"powered-off adapter still advertised NAP")
            prop_set(None,None,other,"org.bluez.Adapter1","Powered",v("b",False))
            wait(stopped,"last powered adapter did not release bridge")
            prop_set(None,None,ADAPTER,"org.bluez.Adapter1","Powered",v("b",True))
            wait(active,"power-on did not restore sharing")
            toggle()
            wait(stopped,"toggle off did not remove NAP and bridge")
            # Disable before NM returns the temporary device-creation profile.
            nap["hold_seed"] = True
            before = len(nap["profiles"])
            toggle()
            wait(lambda:nap["held_seed"],"bridge setup reply was not held")
            toggle()
            GLib.idle_add(nap["held_seed"].pop())
            wait(stopped,"late bridge setup reply leaked a profile")
            assert len(nap["profiles"]) == before, "cancelled setup activated sharing"
            # Disable while AddAndActivateConnection2 is outstanding.
            nap["hold_activation"] = True
            toggle()
            wait(lambda:nap["held_activation"],"activation reply was not held")
            before = sum(member=="Register" for member,_ in calls)
            toggle()
            GLib.idle_add(nap["held_activation"].pop())
            wait(stopped,"late activation reply leaked bridge")
            assert sum(member=="Register" for member,_ in calls)==before
            # Cancel an activation still negotiating its IP configuration.
            nap["activating"] = True
            toggle()
            wait(lambda:nap["active"],"activation wait did not start")
            old = next(iter(nap["active"]))
            prop_set(None,None,ADAPTER,"org.bluez.Adapter1","Powered",v("b",False))
            wait(stopped,"power-off did not cancel activation wait")
            prop_set(None,None,old,NM + ".Connection.Active","State",v("u",2))
            time.sleep(.15)
            assert stopped(), "stale NM state restarted sharing"
            nap["activating"] = False
            prop_set(None,None,ADAPTER,"org.bluez.Adapter1","Powered",v("b",True))
            wait(active,"activation after cancellation failed")
            toggle(); wait(stopped,"cleanup before held registration failed")
            nap["hold_register"] = True
            toggle()
            wait(lambda:nap["held_register"],"registration reply was not held")
            toggle()
            GLib.idle_add(nap["held_register"].pop())
            wait(stopped,"stale registration reply leaked NAP")
            # An active failure during an outstanding BlueZ call must not be missed.
            nap["hold_register"] = True
            toggle()
            wait(lambda:nap["held_register"],"second registration reply was not held")
            old = next(iter(nap["active"]))
            prop_set(None,None,old,NM + ".Connection.Active","State",v("u",4))
            wait(failed,"active failure during registration was ignored")
            GLib.idle_add(nap["held_register"].pop())
            wait(stopped,"active failure during registration leaked sharing")
            toggle() # Clear the saved enabled intent before the next startup test.
            wait(lambda:sharing_menu()["toggle_state"]==0,"saved enable intent did not clear")
            # A failure signal arriving before an older Get(State=active) reply wins.
            nap["fail_get"] = True
            before = sum(member=="Register" for member,_ in calls)
            toggle()
            wait(lambda:stopped() and failed(),"new failure was lost behind stale Get state")
            assert sum(member=="Register" for member,_ in calls) == before
            toggle()
            wait(lambda:sharing_menu()["toggle_state"]==0,"enable intent did not clear after state race")
            # A denied activation is visible and never retried in a loop.
            nap["fail_activation"] = True
            toggle()
            wait(failed,"activation failure not shown")
            before = len(calls)
            prop_set(None,None,DEVICE,"org.bluez.Device1","RSSI",v("n",-40))
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("StatusIcon",False))
            time.sleep(.2)
            assert not any(member=="AddAndActivateConnection2" for member,_ in calls[before:])
            retry(); wait(active,"manual retry did not start sharing")
            old = next(iter(nap["active"]))
            prop_set(None,None,old,NM + ".Connection.Active","State",v("u",4))
            wait(lambda:stopped() and failed(),"NM active failure left NAP registered")
            retry(); wait(active,"retry after active failure did not recover")
            toggle(); wait(stopped,"stop before registration failure failed")
            nap["fail_register"] = True
            toggle()
            wait(lambda:stopped() and failed(),"registration failure did not roll back bridge")
            retry(); wait(active,"retry after registration failure did not recover")
            # Plugin and daemon lifetimes cannot leave a server pointing to an absent bridge.
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("Networking",False))
            wait(stopped,"disabled plugin retained sharing")
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("Networking",True))
            wait(active,"plugin re-enable did not restore sharing")
            nap["servers"].clear()
            call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","ReleaseName","(s)",("org.bluez",))
            wait(stopped,"BlueZ loss retained shared bridge")
            call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","RequestName","(su)",("org.bluez",0))
            wait(active,"BlueZ restart did not restore sharing")
            call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","ReleaseName","(s)",(NM,))
            wait(stopped,"NetworkManager loss retained NAP")
            call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","RequestName","(su)",(NM,0))
            wait(active,"NetworkManager restart did not restore sharing")
            nap["fail_unregister"] = True
            toggle()
            wait(lambda:stopped() and failed(),"failed unregister did not clean up owned resources")
            toggle(); wait(lambda:active() and not failed(),"sharing checkbox did not recover after cleanup error")
            process.terminate()
            _, stderr = process.communicate(timeout=5)
            process = None
            assert stopped(), "shutdown retained owned sharing resources"
            assert stderr.splitlines() == [
                "blueman-rs: NetworkManager connection failed",
                "blueman-rs: GDBus.Error:org.freedesktop.NetworkManager.PermissionDenied: test sharing denied",
                "blueman-rs: GDBus.Error:org.bluez.Error.Failed: test NAP registration failure",
                "blueman-rs: GDBus.Error:org.bluez.Error.Failed: test NAP unregister failure",
            ],stderr
            print("NAP PASS: shared bridge, volatile ownership, menu, multi-adapter/power lifecycle, late replies, cancellation, failures/retry, daemon restarts and shutdown cleanup")
            return
        if "--ble-no-cache" in sys.argv:
            ancs["fail"] = False
            def pending_menu():
                return next((r for r in call(NAME,PATH,NAME,"GetMenu")[0] if any(c.get("text") == "Activate iPhone notifications" for c in r.get("submenu",[]))),None)
            wait(pending_menu,"uncached device has no activation action")
            row = pending_menu()
            index = next(i for i,c in enumerate(row["submenu"]) if c.get("text") == "Activate iPhone notifications")
            call(NAME,PATH,NAME,"ActivateMenuItem","(ai)",([row["id"],index],))
            wait(lambda: all(objects[path][GATT]["Notifying"].unpack() for path in (ANCS_SOURCE,ANCS_DATA)),"explicit activation did not discover GATT services",timeout=10)
            assert ble_link["connects"] == 2, "uncached activation did not establish the second bearer"
            ancs_event(0,99)
            wait(lambda: any(n[3] == "Notice 99" for n in notifications.values()),"uncached activation did not deliver notifications")
            assert ble_link["scan_owner"] is None
            print("BLE PASS: explicit activation discovers uncached GATT services and delivers notifications")
            return
        if "--ble-cancel" in sys.argv:
            wait(lambda: ble_link["held"], "shared BLE connection did not start")
            assert ble_link["connects"] == 1, "AMS and ANCS did not share the pending connection"
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("AMS",False))
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("ANCS",False))
            wait(lambda: ble_link["scan_owner"] is None, "disabling clients leaked BLE discovery")
            time.sleep(1.2)
            assert ble_link["connects"] == 1, "cancelled activation sent another Connect"
            assert not disconnected, "cancellation disconnected an audio link"
            print("BLE PASS: shared connection cancellation and discovery cleanup")
            return
        if "--ble-unavailable" in sys.argv:
            def unavailable():
                return any(c.get("text") in ("Retry Apple Media Service","Retry iPhone notifications") for r in call(NAME,PATH,NAME,"GetMenu")[0] for c in r.get("submenu",[]))
            wait(unavailable,"unavailable LE bearer did not expose Retry",timeout=10)
            attempts = ble_link["connects"]
            time.sleep(1)
            assert attempts == 3 and ble_link["connects"] == attempts, "BLE retry limit was not respected"
            assert ble_link["scan_owner"] is None, "failed BLE activation leaked discovery"
            print("BLE PASS: bounded retries when Classic works but LE never becomes ready")
            return
        if MPRIS_MULTI:
            path = "/org/mpris/MediaPlayer2"
            interface = "org.mpris.MediaPlayer2.Player"
            first = "org.mpris.MediaPlayer2.blueman_rs_hci0_dev_01_23_45_67_89_AB"
            second = "org.mpris.MediaPlayer2.blueman_rs_hci0_dev_01_23_45_67_89_B2"
            def exists(name):
                return call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","NameHasOwner","(s)",(name,))[0]
            def props(name):
                if not exists(name): return {}
                return call(name,path,"org.freedesktop.DBus.Properties","GetAll","(s)",(interface,))[0]
            wait(lambda: props(first).get("Metadata",{}).get("xesam:title") == "Test track" and props(second).get("Metadata",{}).get("xesam:title") == "Other track", "per-phone MPRIS metadata mixed or missing")
            owner1 = call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","GetNameOwner","(s)",(first,))[0]
            owner2 = call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","GetNameOwner","(s)",(second,))[0]
            assert owner1 != owner2, "MPRIS phones share a connection/object path"
            before = len(ams_writes)
            call(first,path,interface,"Play")
            call(second,path,interface,"Next")
            assert ams_writes[before:] == [(AMS_REMOTE,bytes([0])),(OTHER_AMS_REMOTE,bytes([3]))], ams_writes[before:]
            prop_set(None,None,DEVICE,"org.bluez.Device1","Connected",v("b",False))
            wait(lambda: not exists(first),"disconnected phone remained exported")
            assert exists(second), "disconnecting one phone removed the other MPRIS player"
            assert call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","GetNameOwner","(s)",(second,))[0] == owner2
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("AMS",False))
            wait(lambda: not exists(second),"AMS disable left second player")
            print("MPRIS PASS: separate phones have isolated owners, metadata, commands and lifetimes")
            return
        if BLE_PAIRING:
            def pairing_row():
                return next((r for r in call(NAME,PATH,NAME,'GetMenu')[0] if r['id']==20<<8), {'sensitive':False})
            def discoverable(): return objects[ADAPTER]['org.bluez.Adapter1']['Discoverable'].unpack()
            def pairing_adverts():
                return [root for root in phone_adverts if presence_control['names'][root].endswith(' BLE')]
            def active(): return discoverable() and bool(pairing_adverts())
            def click_discoverable(): call(NAME,PATH,NAME,'ActivateMenuItem','(ai)',([20<<8],))
            def toggle():
                if discoverable() and active():
                    click_discoverable()
                else:
                    if discoverable(): click_discoverable()
                    wait(lambda: pairing_row()['sensitive'],'discoverability stayed disabled during name restoration')
                    click_discoverable()
            assert not phone_adverts,'ANCS advertised before any eligible device was paired'
            assert not any('Pair ANCS device' in r.get('text','') for r in call(NAME,PATH,NAME,'GetMenu')[0]),'separate BLE pairing action remained'
            plugins=call(NAME,PATH,NAME,'QueryPlugins')[0]
            toggle(); wait(lambda: active() and len(phone_adverts)==1,'BLE pairing did not advertise before trust')
            assert call(NAME,PATH,NAME,'QueryPlugins')[0]==plugins,'pairing changed plugin preferences'
            assert not pair_control['calls'],'cached ANCS objects triggered pairing'
            assert objects[ADAPTER]['org.bluez.Adapter1']['Alias'].unpack()=='Pairing host BLE','BLE pairing name missing'
            stranger=Gio.DBusConnection.new_for_address_sync(os.environ['DBUS_SESSION_BUS_ADDRESS'],
                Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,None,None)
            stranger.emit_signal(None,DEVICE,'org.freedesktop.DBus.Properties','PropertiesChanged',
                v('(sa{sv}as)',('org.bluez.Device1',{'Connected':v('b',True),'AddressType':v('s','random')},[])))
            stranger.flush_sync(None); time.sleep(.2); stranger.close_sync(None)
            assert not pair_control['calls'],'spoofed connection triggered pairing'
            prop_set(None,None,RECENT,'org.bluez.Device1','Connected',v('b',True))
            prop_set(None,None,DEVICE,'org.bluez.Device1','Connected',v('b',True))
            time.sleep(.2)
            assert not pair_control['calls'],'Classic link or non-ANCS peer triggered pairing'
            # A new Classic-only ANCS bond must still complete its missing LE bond.
            prop_set(None,None,DEVICE,'org.bluez.Device1','Paired',v('b',True))
            prop_set(None,None,DEVICE,'org.bluez.Device1','Bonded',v('b',True))
            call(NAME,PATH,NAME,'ConnectService','(os)',(RECENT,'00000000-0000-0000-0000-000000000000'))
            prop_set(None,None,DEVICE,'org.bluez.Device1','AddressType',v('s','random'))
            wait(lambda: len(pair_control['held'])==1,'incoming LE ANCS peer was not paired')
            assert not any(member in ('StartNotify','ConnectProfile') for member,args in calls) and ble_link['connects']==0,'ANCS features or Classic activated before LE pairing'
            for _ in range(5): prop_set(None,None,DEVICE,'org.bluez.Device1','UUIDs',objects[DEVICE]['org.bluez.Device1']['UUIDs'])
            time.sleep(.2); assert len(pair_control['calls'])==1,'duplicate pairing requests'
            toggle(); wait(lambda: not active() and not pairing_adverts(),'cancel leaked pairing advertisement')
            assert pair_control['cancelled']==1 and not pair_control['held'],'owned pairing not cancelled'
            wait(lambda: objects[ADAPTER]['org.bluez.Adapter1']['Alias'].unpack()=='Pairing host','cancel did not restore host name')
            prop_set(None,None,DEVICE,'org.bluez.Device1','Connected',v('b',False))
            for key in ('Paired','Bonded','Trusted'): prop_set(None,None,DEVICE,'org.bluez.Device1',key,v('b',False))
            toggle(); wait(lambda: active() and phone_adverts,'second pairing window missing')
            prop_set(None,None,DEVICE,'org.bluez.Device1','Connected',v('b',True))
            wait(lambda: len(pair_control['held'])==1,'second incoming LE peer was not paired')
            ble_link['gatt']=True
            prop_set(None,None,DEVICE,'org.bluez.Device1','Address',v('s','01:23:45:67:89:BB'))
            prop_set(None,None,DEVICE,'org.bluez.Device1','AddressType',v('s','public'))
            prop_set(None,None,DEVICE,'org.bluez.Device1','Paired',v('b',True))
            prop_set(None,None,DEVICE,'org.bluez.Device1','Bonded',v('b',True))
            objects[DEVICE]['org.bluez.Bearer.LE1']={'Connected':v('b',True),'Paired':v('b',True),'Bonded':v('b',True)}
            bus.emit_signal(None,'/','org.freedesktop.DBus.ObjectManager','InterfacesAdded',
                v('(oa{sa{sv}})',(DEVICE,{'org.bluez.Bearer.LE1':objects[DEVICE]['org.bluez.Bearer.LE1']})))
            for pending in pair_control['held']: pending.return_value(v('()',()))
            pair_control['held'].clear()
            wait(lambda: not active() and not pairing_adverts() and objects[DEVICE]['org.bluez.Device1']['Trusted'].unpack(),
                 'pairing did not finish and trust the resolved identity')
            wait(lambda: all(objects[p][GATT]['Notifying'].unpack() for p in (ANCS_SOURCE,ANCS_DATA,AMS_REMOTE,AMS_UPDATE)),
                 'pairing did not release ANCS/AMS activation')
            wait(lambda: objects[ADAPTER]['org.bluez.Adapter1']['Alias'].unpack()=='Pairing host','success did not restore host name')
            assert not disconnected,'BLE-first pairing disconnected another device'
            assert not any(member=='RemoveDevice' for member,args in calls),'pairing removed an existing bond'
            assert call(NAME,PATH,NAME,'QueryPlugins')[0]==plugins,'pairing failed to preserve plugin settings'
            # Another caller's pairing must survive cancelling our observation window.
            prop_set(None,None,DEVICE,'org.bluez.Device1','Connected',v('b',False))
            for key in ('Paired','Bonded','Trusted'): prop_set(None,None,DEVICE,'org.bluez.Device1',key,v('b',False))
            prop_set(None,None,DEVICE,'org.bluez.Device1','AddressType',v('s','random'))
            toggle(); wait(lambda: active() and phone_adverts,'busy-pair window missing')
            pair_control['busy']=True
            prop_set(None,None,DEVICE,'org.bluez.Device1','Connected',v('b',True))
            wait(lambda: len(pair_control['calls'])==3,'busy pairing not observed')
            time.sleep(.2); toggle(); wait(lambda: not active() and not pairing_adverts(),'busy-pair cancellation leaked')
            assert pair_control['cancelled']==1,'another caller pairing was cancelled'
            pair_control['busy']=False
            prop_set(None,None,DEVICE,'org.bluez.Device1','Connected',v('b',False))
            toggle(); wait(lambda: active() and phone_adverts,'user-rename test window missing')
            prop_set(None,None,ADAPTER,'org.bluez.Adapter1','Alias',v('s','User chosen name'))
            toggle(); wait(lambda: not active() and not pairing_adverts(),'rename window did not close')
            wait(lambda: pairing_row()['sensitive'],'user rename restoration did not finish')
            assert objects[ADAPTER]['org.bluez.Adapter1']['Alias'].unpack()=='User chosen name','pairing overwrote user name change'
            prop_set(None,None,ADAPTER,'org.bluez.Adapter1','Alias',v('s','Pairing host'))
            toggle(); wait(lambda: active() and phone_adverts,'power test window missing')
            prop_set(None,None,ADAPTER,'org.bluez.Adapter1','Powered',v('b',False))
            wait(lambda: not active() and not pairing_adverts(),'power loss leaked BLE pairing')
            prop_set(None,None,ADAPTER,'org.bluez.Adapter1','Discoverable',v('b',False))
            prop_set(None,None,ADAPTER,'org.bluez.Adapter1','Powered',v('b',True))
            toggle(); wait(lambda: active() and phone_adverts,'owner-loss test window missing')
            call('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','ReleaseName','(s)',('org.bluez',))
            wait(lambda: not active() and not pairing_adverts(),'BlueZ loss leaked pairing window')
            call('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','RequestName','(su)',('org.bluez',0))
            wait(lambda: active(),'discoverable adapter did not resume BLE pairing after BlueZ restart')
            toggle(); wait(lambda: not active() and not pairing_adverts(),'resumed pairing window did not close')
            presence_control['fail']=True
            toggle(); wait(lambda: not presence_control['fail'] and not active() and not pairing_adverts(),'failed registration leaked BLE pairing')
            # Another Bluetooth UI can start the same normal discoverability flow.
            prop_set(None,None,ADAPTER,'org.bluez.Adapter1','Discoverable',v('b',False))
            wait(lambda: pairing_row()['sensitive'],'name restoration after failed advertisement did not finish')
            prop_set(None,None,ADAPTER,'org.bluez.Adapter1','Discoverable',v('b',True))
            wait(lambda: active(),'external discoverability did not enable BLE-first pairing')
            toggle(); wait(lambda: not active() and not pairing_adverts(),'external discoverability did not stop')
            presence_control['hold']=True
            toggle(); wait(lambda: presence_control['held'],'late-registration test did not hold')
            held_root=presence_control['registrations'][-1]
            toggle(); wait(lambda: not active(),'cancel did not close registration window')
            presence_control['hold']=False
            toggle(); wait(lambda: active() and len(pairing_adverts())==2,'replacement pairing window missing')
            for pending in presence_control['held']: pending.return_value(v('()',()))
            presence_control['held'].clear()
            wait(lambda: held_root in presence_control['unregistered'] and len(pairing_adverts())==1,'late registration leaked')
            assert active(),'old registration cancelled the replacement pairing window'
            toggle(); wait(lambda: not active() and not pairing_adverts(),'replacement window did not cancel')
            toggle(); wait(lambda: active() and phone_adverts,'release test window missing')
            owner,advert=phone_adverts[pairing_adverts()[0]]
            # BlueZ releases its controller instance before calling Release.
            phone_adverts.pop(advert)
            call(owner,advert,ADVERTISEMENT,'Release')
            wait(lambda: not active(),'BlueZ release left pairing window open')
            toggle(); wait(lambda: active() and phone_adverts,'shutdown test window missing')
            prop_set(None,None,DEVICE,'org.bluez.Device1','Connected',v('b',True))
            wait(lambda: len(pair_control['held'])==1,'shutdown pairing request missing')
            process.terminate(); assert process.wait(timeout=5)==0
            _,stderr=process.communicate(); process=None
            assert not phone_adverts and pair_control['cancelled']==2,'shutdown leaked advertisement or pending pairing'
            assert objects[ADAPTER]['org.bluez.Adapter1']['Alias'].unpack()=='Pairing host','shutdown leaked BLE host name'
            assert 'panicked' not in stderr,stderr
            print('BLE PAIRING PASS: normal discoverability, untrusted incoming ANCS peer, LE verification, spoof/cached rejection, one Pair request, feature suppression/restoration, trust after identity resolution, own/foreign cancellation, registration failure/release, BlueZ/power loss and shutdown cleanup')
            return
        if ANCS:
            phone_name = objects[DEVICE]["org.bluez.Device1"]["Alias"].unpack()
            def children():
                return next((r.get("submenu", []) for r in call(NAME, PATH, NAME, "GetMenu")[0] if r.get("text") == phone_name), [])
            def retry_visible():
                return any(r.get("text") == "Retry iPhone notifications" for r in children())
            def retry():
                row = next(r for r in call(NAME, PATH, NAME, "GetMenu")[0] if r.get("text") == phone_name)
                index = next(i for i,r in enumerate(row["submenu"]) if r.get("text") == "Retry iPhone notifications")
                call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", ([row["id"],index],))
            def mirrored():
                return {i:n for i,n in notifications.items() if n[0].endswith("com.example.mail")}
            def ready():
                return all(objects[p][GATT]["Notifying"].unpack() for p in (ANCS_SOURCE,ANCS_DATA)) and not retry_visible()
            def disconnect():
                prop_set(None,None,DEVICE,"org.bluez.Device1","Connected",v("b",False))
                wait(lambda: not mirrored(), "disconnect left mirrored notifications")
                wait(lambda: not objects[ANCS_SOURCE][GATT]["Notifying"].unpack(), "disconnect leaked Source subscription")
                assert not objects[ANCS_DATA][GATT]["Notifying"].unpack()
            wait(retry_visible,"ANCS permission error has no retry")
            assert ble_link["connects"] == 2, "Classic resolution was mistaken for GATT readiness"
            assert ble_link["scan_owner"] is None, "discovery leaked after authorization failure"
            assert not ancs["requests"]
            ancs["fail"] = False
            retry()
            wait(ready,"ANCS subscription setup failed")
            # BlueZ translates Service Changed into GATT interface removal/recreation.
            before_connects = ble_link["connects"]
            service = objects[ANCS_SERVICE].pop("org.bluez.GattService1")
            bus.emit_signal(None,"/","org.freedesktop.DBus.ObjectManager","InterfacesRemoved",
                v("(oas)",(ANCS_SERVICE,["org.bluez.GattService1"])))
            wait(lambda: not any(objects[p][GATT]["Notifying"].unpack() for p in (ANCS_SOURCE,ANCS_DATA)),
                 "ANCS service removal left subscriptions")
            objects[ANCS_SERVICE]["org.bluez.GattService1"] = service
            bus.emit_signal(None,"/","org.freedesktop.DBus.ObjectManager","InterfacesAdded",
                v("(oa{sa{sv}})",(ANCS_SERVICE,objects[ANCS_SERVICE])))
            wait(ready,"ANCS service republication did not restore subscriptions")
            assert ble_link["connects"] == before_connects,"ANCS service change reconnected the device"
            assert ancs["subscriptions"][-2:] == [ANCS_DATA,ANCS_SOURCE]
            assert ancs["subscriptions"][:2] == [ANCS_DATA,ANCS_SOURCE], "Source subscribed before Data"
            ancs_event(0,42)
            wait(lambda: len(mirrored()) == 1,"notification was not mirrored")
            notification_id = next(iter(mirrored()))
            n = mirrored()[notification_id]
            assert n[3] == "Notice 42" and n[4] == "Subtitle\nMessage &lt;b&gt;literal&lt;/b&gt; 👋", n
            assert n[5] == [], "unexpected notification actions"
            before = sum(member == "Notify" and args[0].endswith("com.example.mail") for member,args in calls)
            ancs_event(1,42)
            wait(lambda: sum(member == "Notify" and args[0].endswith("com.example.mail") for member,args in calls) > before,"modified event not delivered")
            assert list(mirrored()) == [notification_id]
            assert mirrored()[notification_id][1] == notification_id
            assert mirrored()[notification_id][6]["suppress-sound"]
            notifications.pop(notification_id)
            bus.emit_signal(None,"/org/freedesktop/Notifications","org.freedesktop.Notifications","NotificationClosed",v("(uu)",(notification_id,2)))
            time.sleep(.1)
            before = len(ancs["requests"])
            ancs_event(1,42)
            time.sleep(.2)
            assert not mirrored() and len(ancs["requests"]) == before, "dismissed notification reappeared"
            before=len(ancs['requests'])
            for flags in (4, 0x15, 0x1c):
                ancs_event(0,43,flags=flags)
            time.sleep(.2)
            assert not mirrored() and len(ancs['requests'])==before,'backlog with action flags was redisplayed or fetched'
            ancs_event(1,43,flags=4)
            wait(lambda: len(mirrored()) == 1,'live update of skipped backlog was lost')
            ancs_event(2,43)
            wait(lambda: not mirrored(),"removed event did not close notification")
            def invoke(id,key,connection=bus):
                connection.emit_signal(None,'/org/freedesktop/Notifications','org.freedesktop.Notifications','ActionInvoked',v('(us)',(id,key)))
            def with_actions(uid,flags,labels):
                ancs_event(0,uid,flags=flags)
                wait(lambda: any(n[3]==f'Notice {uid}' for n in mirrored().values()),'action notification missing')
                id,n=next((i,n) for i,n in mirrored().items() if n[3]==f'Notice {uid}')
                assert n[5][1::2]==labels,n
                return id,n[5][::2]
            action_id,keys=with_actions(60,24,['Open','Dismiss'])
            assert ancs['requested_labels'][60]==[6,7]
            stranger=Gio.DBusConnection.new_for_address_sync(os.environ['DBUS_SESSION_BUS_ADDRESS'],
                Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT|Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,None,None)
            invoke(action_id,keys[0],stranger); stranger.flush_sync(None)
            time.sleep(.1)
            assert not ancs['actions'],'another bus client invoked a phone action'
            stranger.close_sync(None)
            invoke(action_id,'default'); invoke(action_id,'invalid')
            time.sleep(.1)
            assert not ancs['actions'],'unadvertised action executed'
            invoke(action_id,keys[0]); invoke(action_id,keys[0]); invoke(action_id,keys[1])
            # Notification servers may close the popup immediately after emitting its action.
            notifications.pop(action_id)
            bus.emit_signal(None,'/org/freedesktop/Notifications','org.freedesktop.Notifications','NotificationClosed',v('(uu)',(action_id,2)))
            wait(lambda: ancs['actions']==[(60,0)],'positive action was lost or duplicated')
            time.sleep(.1); assert ancs['actions']==[(60,0)]
            action_id,keys=with_actions(61,16,['Dismiss'])
            invoke(action_id,keys[0])
            wait(lambda: ancs['actions']==[(60,0),(61,1)],'negative-only action mapping failed')
            ancs_event(2,61); wait(lambda: not mirrored(),'action notification removal failed')
            action_id,old_keys=with_actions(62,8,['Open'])
            ancs['labels']=('Answer','Reject')
            ancs_event(1,62,flags=24)
            wait(lambda: mirrored()[action_id][5][1::2]==['Answer','Reject'],'updated labels were not displayed')
            invoke(action_id,old_keys[0])
            time.sleep(.1); assert len(ancs['actions'])==2,'stale updated button executed'
            keys=mirrored()[action_id][5][::2]
            ancs_event(2,62); wait(lambda: not mirrored(),'removal left buttons')
            invoke(action_id,keys[0]); time.sleep(.1)
            assert len(ancs['actions'])==2,'removed notification action executed'
            ancs['labels']=('','Dismiss')
            action_id,keys=with_actions(63,24,['Dismiss'])
            invoke(action_id,keys[0]); wait(lambda: ancs['actions'][-1]==(63,1),'empty positive label changed negative mapping')
            ancs_event(2,63); wait(lambda: not mirrored(),'empty-label notification removal failed')
            ancs['labels']=('Open','Dismiss')
            # Removed while an attribute request is in flight: never display stale contents.
            ancs["hold"] = True
            ancs_event(0,44)
            wait(lambda: ancs["held"],"attribute request was not held")
            ancs_event(2,44)
            time.sleep(.5)
            assert not mirrored(),"late attribute reply displayed a removed notification"
            ancs["hold"] = False
            # Removed while Notify is in flight: close the returned desktop ID.
            ancs["notify_hold"] = True
            ancs_event(0,45)
            wait(lambda: ancs["notify_held"],"Notify was not held")
            ancs_event(2,45)
            wait(lambda: not mirrored(),"late Notify reply resurrected removed notification")
            ancs["notify_hold"] = False
            before = ble_link["connects"]
            ble_link["gatt"] = False
            prop_set(None,None,ANCS_DATA,GATT,"Notifying",v("b",False))
            wait(lambda: ready() and ble_link["connects"] > before,"ANCS did not recover a lost LE bearer")
            ancs["bad"] = True
            ancs_event(0,46)
            wait(retry_visible,"malformed attributes did not stop the request stream")
            ancs["bad"] = False
            retry()
            wait(ready,"retry after malformed response failed")
            ancs_event(0,47)
            wait(lambda: len(mirrored()) == 1,"notification after retry missing")
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("ANCS",False))
            wait(lambda: not mirrored(),"plugin disable left notifications")
            wait(lambda: not objects[ANCS_SOURCE][GATT]["Notifying"].unpack(),"plugin disable leaked subscription")
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("ANCS",True))
            wait(ready,"plugin re-enable failed")
            stale_id,stale_keys=with_actions(48,8,['Open'])
            disconnect()
            before_actions=len(ancs['actions'])
            invoke(stale_id,stale_keys[0]); time.sleep(.1)
            assert len(ancs['actions'])==before_actions,'disconnected session action executed'
            prop_set(None,None,DEVICE,"org.bluez.Device1","Connected",v("b",True))
            wait(ready,"reconnect did not restore ANCS")
            before=len(ancs['requests'])
            ancs_event(0,48,flags=0x15)
            ancs_event(0,64,flags=0x1c)
            time.sleep(.2)
            assert not mirrored() and len(ancs['requests'])==before,'reconnect replayed backlog with action flags'
            ancs_event(0,42)
            wait(lambda: len(mirrored())==1,'fresh notification with a reused session UID was lost')
            ancs_event(2,42); wait(lambda: not mirrored(),'fresh notification removal failed')
            # A timeout poisons this response stream until an explicit retry.
            ancs["drop"] = True
            ancs_event(0,49)
            wait(lambda: 49 in ancs["requests"],"stalled request did not start")
            ancs_event(0,50)
            wait(retry_visible,"attribute timeout has no retry",timeout=8)
            assert 50 not in ancs["requests"], "new request sent after a timeout desynchronized the stream"
            ancs["drop"] = False
            retry()
            wait(ready,"retry after timeout failed")
            # A stalled query must also be cancelled promptly by disconnect.
            ancs["drop"] = True
            ancs_event(0,51)
            wait(lambda: 51 in ancs["requests"],"second stalled request did not start")
            disconnect()
            ancs["drop"] = False
            # Notification Source is mandatory; details characteristics are optional.
            prop_set(None,None,ANCS_CONTROL,GATT,"Flags",v("as",["read"]))
            prop_set(None,None,DEVICE,"org.bluez.Device1","Connected",v("b",True))
            wait(lambda: objects[ANCS_SOURCE][GATT]["Notifying"].unpack(),"source-only ANCS failed")
            before = len(ancs["requests"])
            ancs_event(0,52)
            wait(lambda: any(n[3] == "iPhone notification" for n in notifications.values()),"source-only event did not produce a notification")
            assert len(ancs["requests"]) == before
            assert not disconnected, "BLE activation disconnected an audio link"
            assert ble_link["scan_owner"] is None, "discovery leaked after ANCS recovery"
            print("ANCS PASS: replay suppression including action flags, labels and positive/negative actions, spoof/stale/duplicate rejection, authorization retry, fragmented content, replacement, dismissal, removal races, malformed response, disable/reconnect and query cancellation")
            return
        if AMS:
            phone_name = objects[DEVICE]["org.bluez.Device1"]["Alias"].unpack()
            mpris_name = "org.mpris.MediaPlayer2.blueman_rs_hci0_dev_01_23_45_67_89_AB"
            mpris_path = "/org/mpris/MediaPlayer2"
            mpris_player = "org.mpris.MediaPlayer2.Player"
            property_changes = []
            seeked = []
            seek_subscription = bus.signal_subscribe(mpris_name,mpris_player,"Seeked",mpris_path,None,Gio.DBusSignalFlags.NONE,
                lambda *args: seeked.append(args[-1].unpack()[0]))
            subscription = bus.signal_subscribe(mpris_name, "org.freedesktop.DBus.Properties", "PropertiesChanged", mpris_path, None, Gio.DBusSignalFlags.NONE,
                lambda *args: property_changes.append(args[-1].unpack()))
            def exists():
                return call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","NameHasOwner","(s)",(mpris_name,))[0]
            def props():
                if not exists(): return {}
                try:
                    return call(mpris_name,mpris_path,"org.freedesktop.DBus.Properties","GetAll","(s)",(mpris_player,))[0]
                except GLib.Error: return {}
            def root_props():
                return call(mpris_name,mpris_path,"org.freedesktop.DBus.Properties","GetAll","(s)",("org.mpris.MediaPlayer2",))[0]
            def command(method):
                return call(mpris_name,mpris_path,mpris_player,method)
            def children():
                return next((r.get("submenu", []) for r in call(NAME, PATH, NAME, "GetMenu")[0] if r.get("text") == phone_name), [])
            def has(label):
                return any(r.get("text") == label for r in children())
            def retry():
                row = next(r for r in call(NAME, PATH, NAME, "GetMenu")[0] if r.get("text") == phone_name)
                index = next(i for i,r in enumerate(row["submenu"]) if r.get("text") == "Retry Apple Media Service")
                call(NAME,PATH,NAME,"ActivateMenuItem","(ai)",([row["id"],index],))
            wait(lambda: props().get("Metadata",{}).get("xesam:title") == "Test track", "MPRIS player or metadata missing")
            before_connects = ble_link["connects"]
            service = objects[AMS_SERVICE].pop("org.bluez.GattService1")
            bus.emit_signal(None,"/","org.freedesktop.DBus.ObjectManager","InterfacesRemoved",
                v("(oas)",(AMS_SERVICE,["org.bluez.GattService1"])))
            wait(lambda: not exists() and len(ams_stops)==2,"AMS service removal left player or subscriptions")
            objects[AMS_SERVICE]["org.bluez.GattService1"] = service
            bus.emit_signal(None,"/","org.freedesktop.DBus.ObjectManager","InterfacesAdded",
                v("(oa{sa{sv}})",(AMS_SERVICE,objects[AMS_SERVICE])))
            wait(lambda: props().get("Metadata",{}).get("xesam:title") == "Test track"
                 and all(objects[p][GATT]["Notifying"].unpack() for p in (AMS_REMOTE,AMS_UPDATE)),
                 "AMS service republication did not restore player and subscriptions")
            assert ble_link["connects"] == before_connects,"AMS service change reconnected the device"
            ams_stops.clear()
            assert root_props()["Identity"] == phone_name
            assert not root_props()["CanRaise"] and not root_props()["CanQuit"]
            assert not any(r.get("text") in ("Play","Pause","Next track","Volume down") for r in children()), "duplicate MPRIS controls remained"
            assert props()["CanPlay"] and props()["CanPause"] and props()["CanGoNext"]
            assert not props()["CanGoPrevious"] and not props()["CanSeek"]
            assert ble_link["connects"] == (3 if "--ble-busy" in sys.argv else 2)
            assert ble_link["scan_owner"] is None
            assert (AMS_UPDATE, bytes([2,0,1,2,3])) in ams_writes
            prop_set(None,None,AMS_UPDATE,GATT,"Value",v("ay",[2,0,0]+list(b"Artist")))
            prop_set(None,None,AMS_UPDATE,GATT,"Value",v("ay",[2,3,0]+list(b"120.5")))
            prop_set(None,None,AMS_UPDATE,GATT,"Value",v("ay",[0,1,0]+list(b"1,1,12.5")))
            prop_set(None,None,AMS_UPDATE,GATT,"Value",v("ay",[0,2,0]+list(b"0.42")))
            prop_set(None,None,AMS_UPDATE,GATT,"Value",v("ay",[0,0,0]+list(b"Music")))
            wait(lambda: props().get("PlaybackStatus") == "Playing" and props().get("Volume") == .42, "MPRIS state/volume did not update")
            wait(lambda: root_props()["Identity"] == phone_name + " • Music", "MPRIS identity omitted active player")
            assert props()["Metadata"]["xesam:artist"] == ["Artist"]
            assert props()["Metadata"]["mpris:length"] == 120500000
            assert props()["Position"] >= 12500000
            assert props()["Metadata"]["mpris:trackid"].startswith("/org/blueman_rs/track/")
            prop_set(None,None,AMS_UPDATE,GATT,"Value",v("ay",[0,1,0]+list(b"1,1,30")))
            wait(lambda: 30000000 in seeked, "phone position correction did not emit Seeked")
            command("PlayPause")
            wait(lambda: (AMS_REMOTE,bytes([1])) in ams_writes,"PlayPause did not fall back to Pause")
            prop_set(None,None,AMS_UPDATE,GATT,"Value",v("ay",[0,1,0]+list(b"0,1,12.5")))
            wait(lambda: props().get("PlaybackStatus") == "Paused", "paused status missing")
            command("PlayPause")
            wait(lambda: (AMS_REMOTE,bytes([0])) in ams_writes,"PlayPause did not fall back to Play")
            command("Next")
            wait(lambda: (AMS_REMOTE,bytes([3])) in ams_writes,"Next sent wrong command")
            before = len(ams_writes)
            for method,signature,args in [("Seek","(x)",(1000000,)),("OpenUri","(s)",("file:///tmp/test",)),("Stop",None,())]:
                try:
                    call(mpris_name,mpris_path,mpris_player,method,signature,args)
                    raise AssertionError("unsupported MPRIS method accepted: " + method)
                except GLib.Error as error:
                    assert "NotSupported" in str(error), error
            try:
                call(mpris_name,mpris_path,"org.freedesktop.DBus.Properties","Set","(ssv)",(mpris_player,"Volume",v("d",.9)))
                raise AssertionError("absolute volume setter accepted")
            except GLib.Error: pass
            assert len(ams_writes) == before, "unsupported MPRIS request sent a phone command"
            def set_player(name, signature, value):
                return call(mpris_name,mpris_path,"org.freedesktop.DBus.Properties","Set","(ssv)",(mpris_player,name,v(signature,value)))
            def update(entity, attr, text):
                prop_set(None,None,AMS_UPDATE,GATT,"Value",v("ay",[entity,attr,0]+list(str(text).encode())))
            def activate(label):
                row = next(r for r in call(NAME,PATH,NAME,"GetMenu")[0] if r.get("text") == phone_name)
                index = next(i for i,r in enumerate(row["submenu"]) if r.get("text") == label)
                call(NAME,PATH,NAME,"ActivateMenuItem","(ai)",([row["id"],index],))
            prop_set(None,None,AMS_REMOTE,GATT,"Value",v("ay",list(range(14))))
            update(1,2,0)
            update(1,3,0)
            update(0,2,.4)
            wait(lambda: has("Like track") and has("Player: Music") and props().get("Volume") == .4, "AMS extras missing")
            rows = children()
            assert all(not r["sensitive"] for r in rows if r.get("text", "").startswith(("Player:","Title:"))), rows
            for label, code in [("Like track",11),("Dislike track",12),("Bookmark track",13),("Skip forward",9),("Skip backward",10)]:
                before = len(ams_writes)
                activate(label)
                wait(lambda: len(ams_writes) > before, "extra button did not send command: " + label)
                assert ams_writes[before:] == [(AMS_REMOTE,bytes([code]))], ams_writes[before:]
                wait(lambda: next(r for r in children() if r.get("text") == label)["sensitive"], "AMS button stayed busy")
            ams_feedback["enabled"] = True
            before = len(ams_writes)
            set_player("LoopStatus","s","Track")
            wait(lambda: props().get("LoopStatus") == "Track", "repeat did not follow observed cycle")
            assert ams_writes[before:] == [(AMS_REMOTE,b"\x07")]*2, ams_writes[before:]
            wait(lambda: next(r for r in children() if r.get("text") == "Like track")["sensitive"], "repeat stayed busy")
            set_player("Shuffle","b",True)
            wait(lambda: props().get("Shuffle") is True, "shuffle not enabled")
            wait(lambda: next(r for r in children() if r.get("text") == "Like track")["sensitive"], "shuffle stayed busy")
            set_player("Shuffle","b",False)
            wait(lambda: props().get("Shuffle") is False, "shuffle not disabled")
            wait(lambda: next(r for r in children() if r.get("text") == "Like track")["sensitive"], "shuffle stayed busy")
            before = len(ams_writes)
            set_player("Volume","d",.65)
            wait(lambda: props()["Volume"] != .4, "volume adaptation did not start")
            wait(lambda: next(r for r in children() if r.get("text") == "Like track")["sensitive"], "volume stayed busy")
            assert abs(props()["Volume"] - .65) <= .051, props()
            assert len(ams_writes) - before <= 4, ams_writes[before:]
            set_player("Volume","d",.24)
            wait(lambda: props()["Volume"] < .3, "volume down did not reach target step")
            wait(lambda: next(r for r in children() if r.get("text") == "Like track")["sensitive"], "volume down stayed busy")
            assert abs(props()["Volume"] - .24) <= .051
            # Invalid targets must never reach the phone.
            before = len(ams_writes)
            for name,signature,value in [("Volume","d",float("nan")),("LoopStatus","s","invalid")]:
                try:
                    set_player(name,signature,value)
                    raise AssertionError("invalid property accepted")
                except GLib.Error: pass
            assert len(ams_writes) == before
            # A player that ignores commands must stop after one write, retaining actual state.
            ams_feedback["enabled"] = False
            before = len(ams_writes)
            old = props()["Volume"]
            set_player("Volume","d",.9)
            wait(lambda: has("Retry Apple Media Service"), "missing feedback did not finish with an error")
            assert props()["Volume"] == old and len(ams_writes) == before + 1
            # Successful commands clear the adjustment error without reconnecting.
            command("Next")
            wait(lambda: not has("Retry Apple Media Service"), "AMS error was not cleared")
            before = len(ams_writes)
            set_player("Volume","d",.9)
            wait(lambda: len(ams_writes) > before, "cancellation test did not start adjustment")
            update(0,0,"Different app")
            wait(lambda: has("Retry Apple Media Service"), "app switch did not cancel adjustment")
            assert len(ams_writes) == before + 1
            command("Next")
            wait(lambda: not has("Retry Apple Media Service"), "app switch error was not cleared")
            prop_set(None,None,AMS_REMOTE,GATT,"Value",v("ay",[6]))
            wait(lambda: not props().get("CanPlay",True) and not props().get("CanGoNext",True),"MPRIS capabilities did not follow supported commands")
            prop_set(None,None,AMS_UPDATE,GATT,"Value",v("ay",[2,2,1]+list(b"Short")))
            wait(lambda: props().get("Metadata",{}).get("xesam:title") == "Short…", "truncated MPRIS metadata not marked")
            assert any(interface == mpris_player and "Metadata" in changed for interface,changed,_ in property_changes), "MPRIS did not emit metadata changes"
            assert all("Position" not in changed for _,changed,_ in property_changes), "MPRIS emitted PropertiesChanged for Position"
            old_owner = call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","GetNameOwner","(s)",(mpris_name,))[0]
            before = len(ams_writes)
            set_player("Volume","d",0.0)
            wait(lambda: len(ams_writes) > before, "disable test did not start adjustment")
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("AMS",False))
            wait(lambda: not exists() and len(ams_stops)==2,"plugin disable did not unpublish MPRIS and release subscriptions")
            before = len(ams_writes)
            try:
                call(old_owner,mpris_path,mpris_player,"Play")
                raise AssertionError("retired MPRIS connection accepted a command")
            except GLib.Error: pass
            assert len(ams_writes) == before
            ams_fail["notify"] = True
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("AMS",True))
            wait(lambda: has("Retry Apple Media Service"),"authorization failure has no retry")
            assert not exists(), "MPRIS was exported before subscription setup completed"
            retry()
            wait(exists,"retry did not export MPRIS")
            assert call("org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","GetNameOwner","(s)",(mpris_name,))[0] != old_owner
            prop_set(None,None,DEVICE,"org.bluez.Device1","Connected",v("b",False))
            wait(lambda: not exists() and len(ams_stops)==4,"disconnect left MPRIS player")
            prop_set(None,None,DEVICE,"org.bluez.Device1","Connected",v("b",True))
            wait(exists,"reconnect did not restore MPRIS")
            # Retire an in-flight subscription before setting up the replacement session.
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("AMS",False))
            wait(lambda: len(ams_stops)==6,"cleanup before race failed")
            ams_fail["hold"] = True
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("AMS",True))
            wait(lambda: ams_fail["held"],"StartNotify was not held")
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("AMS",False))
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("AMS",True))
            wait(lambda: len(ams_stops)==7 and exists(),"in-flight subscription leaked or stopped replacement")
            prop_set(None,None,AMS_REMOTE,GATT,"Flags",v("as",["read"]))
            wait(lambda: props().get("CanControl") is False and props().get("Metadata",{}).get("xesam:title")=="Test track","metadata-only MPRIS player failed")
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("AMS",False))
            wait(lambda: not exists(),"metadata-only player did not unpublish")
            ble_link["gatt"] = False
            ble_link["connect_failure"] = True
            call(NAME,PATH,NAME,"SetPluginConfig","(sb)",("AMS",True))
            wait(lambda: has("Retry Apple Media Service"),"connection failure has no retry")
            assert ble_link["scan_owner"] is None
            attempts = ble_link["connects"]
            time.sleep(.5)
            assert ble_link["connects"] == attempts,"connection failure caused retry loop"
            ble_link["connect_failure"] = False
            retry()
            wait(exists,"manual retry did not reconnect GATT and export player")
            before = ble_link["connects"]
            ble_link["gatt"] = False
            prop_set(None,None,AMS_UPDATE,GATT,"Notifying",v("b",False))
            wait(lambda: exists() and props().get("Metadata",{}).get("xesam:title")=="Test track" and ble_link["connects"]>before,"lost LE bearer did not restore MPRIS")
            assert not disconnected
            bus.signal_unsubscribe(subscription)
            bus.signal_unsubscribe(seek_subscription)
            process.terminate()
            _, stderr = process.communicate(timeout=5)
            process = None
            assert stderr.splitlines() == [
                "blueman-rs: AMS player did not report a changed state",
                "blueman-rs: AMS player changed during adjustment",
                "blueman-rs: AMS connection was closed",
            ], stderr
            print("AMS/MPRIS PASS: player discovery, commands, metadata/types/signals, capabilities, extra buttons, repeat/shuffle/volume feedback, unsupported requests, adjustment cancellation, disable/reconnect, stale owners and BLE recovery")
            return
        if SEND_FILES_MENU:
            import json
            send_label = "Send _Files…"
            def menu():
                return call(NAME, PATH, NAME, "GetMenu")[0]
            def device(name):
                return next((row for row in menu() if row.get("text") == name), None)
            def sends(name):
                row = device(name)
                return [child for child in row.get("submenu", []) if child.get("text") == send_label] if row else []
            def activate(name, label):
                row = device(name)
                index = next(i for i, child in enumerate(row["submenu"]) if child.get("text") == label)
                call(NAME, PATH, NAME, "ActivateMenuItem", "(ai)", ([row["id"], index],))
            def send(name):
                activate(name, send_label)
            def clipboard_rows():
                row = device("File phone")
                return {child.get("text"): child for child in row["submenu"]
                        if "clipboard" in child.get("text", "")} if row else {}
            def mouse_rows():
                row = device("File phone")
                return {child["text"]: child for child in row["submenu"]
                        if child.get("text", "").startswith("Share mouse") or
                        child.get("text") == "Disable share"} if row else {}
            def captured(expected):
                if not sender_args.exists():
                    return False
                try:
                    return json.loads(sender_args.read_text()) == expected
                except json.JSONDecodeError:
                    return False
            assert not any(row.get("text") == send_label for row in menu()), "global OBEX send-files action remained"
            assert not sends("Test mouse"), "device without OPP advertised file sending"
            assert not sends("Logi M650"), "HID++ device advertised file sending"
            prop_set(None, None, DEVICE, "org.bluez.Device1", "UUIDs", v("as", ["00001106-0000-1000-8000-00805f9b34fb"]))
            assert not sends("Test mouse"), "FTP-only device advertised Object Push"
            prop_set(None, None, DEVICE, "org.bluez.Device1", "UUIDs", v("as", ["00001105-0000-1000-8000-00805F9B34FB"]))
            wait(lambda: sends("Test mouse"), "OPP device did not gain send-files submenu action")
            assert [child.get("text") for child in device("Test mouse")["submenu"]] == [send_label, "Disconnect"]
            send("Test mouse")
            wait(lambda: captured(["--device", "01:23:45:67:89:AB", "--source", "AA:BB:CC:DD:EE:FF"]), "sender did not receive selected device and adapter")
            sender_args.unlink()
            send("File phone")
            wait(lambda: captured(["--device", "01:23:45:67:89:B1", "--source", "AA:BB:CC:DD:EE:00"]), "sender used the wrong adapter")
            sender_args.unlink()
            assert not clipboard_rows(), "untrusted device advertised clipboard sharing"
            for key, value in [("Bonded", v("b", True)), ("Trusted", v("b", True))]:
                prop_set(None, None, SECOND_PHONE, "org.bluez.Device1", key, value)
            assert not clipboard_rows(), "trusted peer without the service advertised clipboard actions"
            opp_uuid = "00001105-0000-1000-8000-00805f9b34fb"
            prop_set(None, None, SECOND_PHONE, "org.bluez.Device1", "UUIDs",
                     v("as", [opp_uuid, CLIPBOARD_UUID.upper()]))
            wait(lambda: len(clipboard_rows()) == 2,
                 "advertised service did not show clipboard rows with stale bearer state")
            auto = "Auto share clipboard"
            assert not clipboard_rows()[auto]["toggle_state"], "automatic sharing started enabled"
            activate("File phone", auto)
            wait(lambda: clipboard_rows()[auto]["toggle_state"], "auto share checkbox did not activate")
            prop_set(None, None, SECOND_PHONE, "org.bluez.Device1", "Trusted", v("b", False))
            wait(lambda: not clipboard_rows(), "untrusted device kept its clipboard actions")
            prop_set(None, None, SECOND_PHONE, "org.bluez.Device1", "Trusted", v("b", True))
            wait(lambda: bool(clipboard_rows()), "retrusted device did not regain clipboard actions")
            assert not clipboard_rows()[auto]["toggle_state"], "trust revocation kept automatic sharing enabled"
            prop_set(None, None, SECOND_PHONE, "org.bluez.Device1", "UUIDs", v("as", [opp_uuid]))
            wait(lambda: not clipboard_rows(), "peer without the clipboard service kept clipboard actions")
            assert not mouse_rows(), "peer without the mouse sharing UUID showed mouse actions"
            prop_set(None, None, SECOND_PHONE, "org.bluez.Device1", "UUIDs", v("as", [opp_uuid, MOUSE_UUID]))
            wait(lambda: len(mouse_rows()) == 3, "advertising a mouse service did not show all three options")
            assert not clipboard_rows(), "mouse advertisement also enabled clipboard sharing"
            disabled, left, right = "Disable share", "Share mouse (left)", "Share mouse (right)"
            assert all(row["toggle_type"] == "radio" for row in mouse_rows().values())
            assert [label for label, row in mouse_rows().items() if row["toggle_state"]] == [disabled]
            prop_set(None, None, SECOND_PHONE, "org.bluez.Device1", "UUIDs",
                     v("as", [opp_uuid, CLIPBOARD_UUID, MOUSE_UUID]))
            wait(lambda: bool(clipboard_rows()), "combined capability did not show clipboard rows")
            assert [child.get("text") for child in device("File phone")["submenu"]] == [
                send_label, None, "Share clipboard", "Auto share clipboard", None,
                disabled, left, right, None, "Disconnect"]
            activate("File phone", left)
            wait(lambda: mouse_rows()[left]["toggle_state"], "left side did not activate")
            activate("File phone", right)
            wait(lambda: [label for label, row in mouse_rows().items() if row["toggle_state"]] == [right],
                 "mouse directions were not mutually exclusive")
            activate("File phone", right)
            assert mouse_rows()[right]["toggle_state"], "reselecting the active side disabled sharing"
            activate("File phone", disabled)
            wait(lambda: [label for label, row in mouse_rows().items() if row["toggle_state"]] == [disabled],
                 "Disable share did not turn off both sides")
            prop_set(None, None, SECOND_PHONE, "org.bluez.Device1", "Trusted", v("b", False))
            wait(lambda: not mouse_rows(), "untrusted peer kept the mouse sharing actions")
            prop_set(None, None, SECOND_ADAPTER, "org.bluez.Adapter1", "Powered", v("b", False))
            wait(lambda: sends("File phone") and not sends("File phone")[0]["sensitive"], "send-files stayed enabled on an unpowered target adapter")
            assert sends("Test mouse")[0]["sensitive"], "an unrelated powered-off adapter disabled file sending"
            try:
                send("File phone")
                raise AssertionError("disabled send-files action was accepted")
            except GLib.Error:
                pass
            assert not sender_args.exists()
            call(NAME, PATH, NAME, "SetPluginConfig", "(sb)", ("DisconnectItems", False))
            assert [child.get("text") for child in device("Test mouse")["submenu"]] == [send_label]
            prop_set(None, None, DEVICE, "org.bluez.Device1", "UUIDs", v("as", []))
            wait(lambda: device("Test mouse") is None, "empty submenu survived removal of OPP support with DisconnectItems disabled")
            prop_set(None, None, SECOND_PHONE, "org.bluez.Device1", "Connected", v("b", False))
            wait(lambda: device("File phone") is None, "disconnected device kept its submenu")
            process.terminate()
            assert process.wait(timeout=5) == 0
            _, stderr = process.communicate()
            assert not stderr, stderr
            process = None
            print("PASS: per-device Object Push routing, clipboard and mouse UUID gating, and mouse side selection")
            return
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
                nap["servers"].pop(ADAPTER,None)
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
            initial = tray_call("com.canonical.dbusmenu", "GetLayout", "(iias)", (0, -1, []), menu=True)
            battery = "org.bluez.Battery1"
            prop_set(None, None, DEVICE, battery, "Percentage", v("y", 74))
            wait(lambda: "Test mouse 🔋74%" in call(NAME, PATH, NAME, "GetToolTipText")[0],
                 "battery update did not reach tooltip")
            assert tray_call("com.canonical.dbusmenu", "GetLayout", "(iias)", (0, -1, []), menu=True) == initial, \
                "battery update changed the menu or its revision"
            initial = initial[1]
            mouse = next(row for row in initial[2] if row[1].get("label") == "Test mouse")
            disconnect = next(row for row in mouse[2] if row[1].get("label") == "Disconnect")
            tray_call("com.canonical.dbusmenu", "Event", "(isvu)",
                (disconnect[0], "clicked", v("i", 0), 0), menu=True)
            wait(lambda: DEVICE in disconnected, "submenu click did not reach its device action")
            share = next(row for row in initial[2] if row[1].get("label") == "Share Internet")
            assert share[1]["toggle-state"] == 1
            tray_call("com.canonical.dbusmenu", "Event", "(isvu)",
                (share[0], "clicked", v("i", 0), 0), menu=True)
            wait(lambda: not nap["servers"], "tray click did not reach the backend")
            wait(lambda: next(row for row in tray_layout()[2]
                if row[1].get("label") == "Share Internet")[1]["toggle-state"] == 0,
                "backend change did not update the tray")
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
            print("PASS: NAP hotplug, single-process SNI actions/state/exit, GTK fallback, panel restart")
            return
        if PROXIMITY_LOCK:
            wait(lambda: len(phone_adverts) == 1, 'ANCS advertisement not registered')

            def reason_signal(interface, reason):
                bus.emit_signal(None, RECENT, interface, 'Disconnected',
                                v('(ss)', ('org.bluez.Reason.' + reason, reason)))

            def phone(connected, reason='Timeout'):
                if PROXIMITY_REASONS:
                    for bearer in PHONE_BEARERS:
                        prop_set(None, None, RECENT, bearer, 'Connected', v('b', connected))
                    if not connected and reason:
                        reason_signal('org.bluez.Device1', reason)
                prop_set(None, None, RECENT, 'org.bluez.Device1', 'Connected', v('b', connected))

            def device_menu():
                return next((r for r in call(NAME, PATH, NAME, 'GetMenu')[0]
                             if r.get('text') == 'Offline device'), None)

            def select(label):
                row = device_menu()
                index = next(i for i, c in enumerate(row['submenu']) if c['text'] == label)
                call(NAME, PATH, NAME, 'ActivateMenuItem', '(ai)', ([row['id'], index],))

            def sleep_state(sleeping):
                prop_set(None, None, LOGIN_PATH, LOGIN + '.Manager', 'PreparingForSleep', v('b', sleeping))
                bus.emit_signal(None, LOGIN_PATH, LOGIN + '.Manager', 'PrepareForSleep', v('(b)', (sleeping,)))

            def power(on):
                prop_set(None, None, ADAPTER, 'org.bluez.Adapter1', 'Powered', v('b', on))

            phone(True)
            wait(device_menu, 'connected iPhone absent')
            label = 'Lock session on disconnect'
            row = next(c for c in device_menu()['submenu'] if c['text'] == label)
            assert row['toggle_state'] == 0 and row['sensitive'], row
            select(label)
            settings = root_path / 'config/blueman-rs/lock-phones'
            wait(lambda: settings.exists() and settings.read_text() == '01:23:45:67:89:B0\n',
                 'lock checkbox was not saved')
            # Power changes before or after the Connected edge must suppress it.
            time.sleep(5.2)
            phone(False)
            time.sleep(.2)
            power(False)
            time.sleep(2.2)
            assert not desktop['calls'], desktop
            power(True)
            phone(True)
            time.sleep(5.2)
            if PROXIMITY_REASONS:
                # A bearer timeout while the other link remains up is insufficient.
                le = PHONE_BEARERS[0]
                prop_set(None, None, RECENT, le, 'Connected', v('b', False))
                reason_signal(le, 'Timeout')
                time.sleep(2.2)
                assert not desktop['calls'], desktop
                # An early aggregate update cannot trigger while Classic still reads up.
                reason_signal('org.bluez.Device1', 'Timeout')
                prop_set(None, None, RECENT, 'org.bluez.Device1', 'Connected', v('b', False))
                time.sleep(2.2)
                assert not desktop['calls'], desktop
                phone(True)
                for reason in ('Unknown', 'Local', 'Remote', 'Suspend', 'Authentication', None):
                    phone(False, reason)
                    time.sleep(2.2)
                    assert not desktop['calls'], (reason, desktop)
                    phone(True)
            phone(False)
            wait(lambda: desktop['calls'] == ['Lock'], 'unexplained drop did not lock')
            phone(True)
            wait(lambda: desktop['calls'] == ['Lock', 'Unlock'], 'reconnect did not unlock its own lock')
            # A short flap or an explicit disconnect must not lock.
            phone(False)
            time.sleep(.2)
            phone(True)
            time.sleep(2.2)
            select('Disconnect')
            wait(lambda: RECENT in disconnected, 'explicit disconnect was not sent')
            phone(False)
            time.sleep(2.2)
            assert desktop['calls'] == ['Lock', 'Unlock'], desktop
            phone(True)
            # Cancel a queued lock when suspend starts, including if the device reconnects during sleep.
            phone(False)
            time.sleep(.2)
            sleep_state(True)
            phone(True)
            time.sleep(2.2)
            assert desktop['calls'] == ['Lock', 'Unlock'], desktop
            session_locked(True)
            sleep_state(False)
            phone(False)
            phone(True)
            time.sleep(5.2)
            assert desktop['calls'] == ['Lock', 'Unlock'], desktop
            # A lock already present on loss is never claimed by the applet.
            phone(False)
            wait(lambda: desktop['calls'] == ['Lock', 'Unlock', 'Lock'], 'drop did not request lock')
            phone(True)
            time.sleep(2.2)
            assert desktop['calls'] == ['Lock', 'Unlock', 'Lock'], desktop
            session_locked(False)
            phone(False)
            expected = ['Lock', 'Unlock', 'Lock', 'Lock']
            wait(lambda: desktop['calls'] == expected, 'second unexplained drop did not lock')
            phone(True)
            time.sleep(.2)
            sleep_state(True)
            time.sleep(2.2)
            assert desktop['calls'] == expected, desktop
            sleep_state(False)
            select(label)
            wait(lambda: settings.read_text() == '', 'lock checkbox was not cleared')
            phone(False)
            time.sleep(2.2)
            assert desktop['calls'] == expected, desktop
            process.terminate()
            assert process.wait(timeout=5) == 0
            _, stderr = process.communicate()
            process = None
            assert all(line.startswith('iPhone auto-connect: ANCS solicitation registered')
                       for line in stderr.splitlines()), stderr
            print('PASS: iPhone workstation lock, reconnect ownership, checkbox persistence, manual disconnect, power and suspend')
            return
        if AUTOCONNECT_PHONE:
            wait(lambda: len(phone_adverts)==1,'ANCS solicitation did not register')
            original_root=next(iter(phone_adverts))
            prop_set(None,None,RECENT,'org.bluez.Device1','Connected',v('b',True))
            def device_row(alias):
                return next((r for r in call(NAME,PATH,NAME,'GetMenu')[0] if r.get('text')==alias),None)
            def auto_row(alias):
                row=device_row(alias)
                return next((c for c in row.get('submenu',[]) if c.get('text')=='_Auto-connect'),None) if row else None
            wait(lambda: device_row('Offline device') is not None,'connected iPhone absent from menu')
            assert auto_row('Offline device') is None,'iPhone exposed an Auto-connect checkbox'
            assert auto_row('Logi M650') is None,'BLE HID device exposed redundant auto-connect checkbox'
            assert auto_row('Test mouse')['toggle_state']==1,'other device lost its Auto-connect setting'
            call(NAME,PATH,NAME,'SetPluginConfig','(sb)',('AutoConnect',False))
            assert original_root in phone_adverts,'disabling AutoConnect stopped ANCS solicitation'
            prop_set(None,None,RECENT,'org.bluez.Device1','Trusted',v('b',False))
            wait(lambda: original_root in presence_control['unregistered'],'untrusted phone kept ANCS advertising')
            prop_set(None,None,RECENT,'org.bluez.Device1','Paired',v('b',False))
            prop_set(None,None,RECENT,'org.bluez.Device1','Trusted',v('b',True))
            time.sleep(.1)
            assert not phone_adverts,'unpaired phone kept ANCS advertising'
            prop_set(None,None,RECENT,'org.bluez.Device1','Paired',v('b',True))
            wait(lambda: len(phone_adverts)==1,'paired phone did not restore ANCS advertising')
            prop_set(None,None,RECENT,'org.bluez.Device1','Connected',v('b',False))
            wait(lambda: device_row('Offline device') is None,'auto-connect checkbox kept disconnected phone in active menu')
            owner,advert=next(iter(phone_adverts.values()))
            assert not connection_ops,'iPhone dialled while awaiting an incoming connection'
            stranger=Gio.DBusConnection.new_for_address_sync(os.environ['DBUS_SESSION_BUS_ADDRESS'],
                Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,None,None)
            try:
                stranger.call_sync(owner,advert,ADVERTISEMENT,'Release',v('()',()),None,Gio.DBusCallFlags.NONE,5000,None)
                raise AssertionError('untrusted caller released advertisement')
            except GLib.Error as error:
                assert 'Only BlueZ' in str(error),error
            resume_root=next(iter(phone_adverts))
            stranger.emit_signal(None,'/org/freedesktop/login1','org.freedesktop.login1.Manager','PrepareForSleep',v('(b)',(False,)))
            stranger.emit_signal(None,RECENT,'org.freedesktop.DBus.Properties','PropertiesChanged',v('(sa{sv}as)',('org.bluez.Device1',{'RSSI':v('n',-50)},[])))
            stranger.flush_sync(None)
            time.sleep(.1)
            assert next(iter(phone_adverts))==resume_root,'untrusted sender rearmed advertising'
            stranger.close_sync(None)
            def sleeping(state):
                bus.emit_signal(None,'/org/freedesktop/login1','org.freedesktop.login1.Manager','PrepareForSleep',v('(b)',(state,)))
            sleeping(True)
            time.sleep(.1)
            assert next(iter(phone_adverts))==resume_root,'suspend preparation rearmed advertising'
            # Controller state may be lost without any Powered/ActiveInstances property change.
            sleeping(False)
            wait(lambda: resume_root in presence_control['unregistered'] and len(phone_adverts)==1
                 and next(iter(phone_adverts))!=resume_root,'resume did not replace stale advertising')
            # An incoming known-phone link must not provoke a competing outbound dial.
            prop_set(None,None,RECENT,'org.bluez.Device1','Connected',v('b',True))
            wait(lambda: device_row('Offline device') is not None,'incoming phone did not appear')
            prop_set(None,None,RECENT,'org.bluez.Device1','Connected',v('b',False))
            prop_set(None,None,RECENT,'org.bluez.Device1','RSSI',v('n',127))
            fast_root=next(iter(phone_adverts))
            assert presence_control['intervals'][fast_root]==20,'initial advertising was not fast'
            time.sleep(32)
            assert not connection_ops,'iPhone was polled or dialled alongside solicitation'
            assert len(phone_adverts)==1,'solicitation disappeared on incoming link or disconnect'
            slow_root=next(iter(phone_adverts))
            assert fast_root in presence_control['unregistered'] and presence_control['intervals'][slow_root]==760,'advertising did not switch to Apple slow interval'
            for _ in range(5):
                bus.emit_signal(None,RECENT,'org.freedesktop.DBus.Properties','PropertiesChanged',v('(sa{sv}as)',('org.bluez.Device1',{'RSSI':v('n',-50)},[])))
            sleeping(False)
            wait(lambda: slow_root in presence_control['unregistered'] and len(phone_adverts)==1
                 and presence_control['intervals'][next(iter(phone_adverts))]==20,'resume did not restart fast advertising')
            root=next(iter(phone_adverts))
            call(NAME,PATH,NAME,'SetPluginConfig','(sb)',('ANCS',False))
            wait(lambda: root in presence_control['unregistered'],'disabling ANCS leaked solicitation')
            sleeping(False)
            time.sleep(.1)
            assert not phone_adverts,'resume enabled disabled ANCS'
            presence_control['hold']=True
            call(NAME,PATH,NAME,'SetPluginConfig','(sb)',('ANCS',True))
            wait(lambda: presence_control['held'],'registration was not held')
            held_root=presence_control['registrations'][-1]
            call(NAME,PATH,NAME,'SetPluginConfig','(sb)',('ANCS',False))
            for invocation in presence_control['held']: invocation.return_value(v('()',()))
            presence_control['held'].clear(); presence_control['hold']=False
            wait(lambda: held_root in presence_control['unregistered'],'late registration leaked solicitation')
            call(NAME,PATH,NAME,'SetPluginConfig','(sb)',('ANCS',True))
            wait(lambda: len(phone_adverts)==1,'solicitation did not return')
            previous_root=next(iter(phone_adverts))
            call('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','ReleaseName','(s)',('org.bluez',))
            wait(lambda: previous_root in presence_control['unregistered'],'BlueZ loss left solicitation registered')
            call('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','RequestName','(su)',('org.bluez',0))
            wait(lambda: len(phone_adverts)==1,'BlueZ restart did not restore solicitation')
            assert next(iter(phone_adverts))!=previous_root,'advertisement generation reused stale root'
            powered_root=next(iter(phone_adverts))
            prop_set(None,None,ADAPTER,'org.bluez.Adapter1','Powered',v('b',False))
            wait(lambda: powered_root in presence_control['unregistered'],'power off leaked solicitation')
            prop_set(None,None,ADAPTER,'org.bluez.Adapter1','Powered',v('b',True))
            wait(lambda: len(phone_adverts)==1,'power on did not register solicitation')
            missing_root=next(iter(phone_adverts))
            del objects[ADAPTER][ADVERTISING]
            bus.emit_signal(None,'/','org.freedesktop.DBus.ObjectManager','InterfacesRemoved',v('(oas)',(ADAPTER,[ADVERTISING])))
            wait(lambda: missing_root in presence_control['unregistered'],'manager removal leaked solicitation')
            call(NAME,PATH,NAME,'SetPluginConfig','(sb)',('ANCS',False))
            wait(lambda: not phone_adverts,'advertisement remained after disabling')
            process.terminate(); assert process.wait(timeout=5)==0
            _,stderr=process.communicate(); process=None
            lines=stderr.strip().splitlines()
            assert any(line.startswith('iPhone auto-connect: ANCS solicitation registered ') for line in lines),stderr
            assert not any('SDP' in line for line in lines),stderr
            assert all(line.startswith('iPhone auto-connect: ') for line in lines),stderr
            print('PASS: iPhone ANCS solicitation, no iPhone checkbox, caller checks, Apple fast/slow advertising, no SDP fallback, suspend/resume and plugin/BlueZ/power lifecycle, late registration cleanup, unavailable API')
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
