#!/usr/bin/python3
"""Check running/activatable/absent Owly on a private bus without starting it."""
import os
import pathlib
import subprocess
import sys
import tempfile

with tempfile.TemporaryDirectory(prefix="airdrop-availability-") as temporary:
    root = pathlib.Path(temporary)
    services = root / "services"
    services.mkdir()
    marker = root / "unexpected-activation"
    service = services / "io.github.t4t5.Owly.service"
    service.write_text("[D-BUS Service]\nName=io.github.t4t5.Owly\n"
                       f"Exec=/usr/bin/touch {marker}\n")
    config = root / "bus.conf"
    config.write_text("<busconfig><include>/usr/share/dbus-1/session.conf</include>"
                      f"<servicedir>{services}</servicedir></busconfig>\n")
    bus = subprocess.Popen(["dbus-daemon", "--nofork", "--print-address=1",
                            "--config-file", str(config)], stdout=subprocess.PIPE, text=True)
    try:
        address = bus.stdout.readline().strip()
        assert address, "private bus did not start"
        env = dict(os.environ, DBUS_SESSION_BUS_ADDRESS=address,
                   TEST_OWLY_ACTIVATION_FILE=str(service),
                   TEST_OWLY_ACTIVATION_MARKER=str(marker))
        fixture = pathlib.Path(__file__).with_name("applet-smoke.py")
        result = subprocess.run(["xvfb-run", "-a", "/usr/bin/python3", str(fixture),
                                 sys.argv[1], "--airdrop"], env=env, timeout=60)
        assert not marker.exists(), "availability inspection activated Owly"
    finally:
        bus.terminate()
        bus.wait(timeout=5)
    raise SystemExit(result.returncode)
