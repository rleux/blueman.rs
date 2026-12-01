#!/usr/bin/python3
"""Run installer commands through stubs without changing the host."""
import json
import os
import pathlib
import subprocess
import tempfile

repo = pathlib.Path(__file__).resolve().parent.parent
with tempfile.TemporaryDirectory(prefix="blueman-install-test-") as directory:
    root = pathlib.Path(directory)
    stub = r"""#!/usr/bin/python3
import json,os,pathlib,sys
with open(os.environ['INSTALL_LOG'],'a') as log:
    log.write(json.dumps([pathlib.Path(sys.argv[0]).name]+sys.argv[1:])+'\n')
if pathlib.Path(sys.argv[0]).name=='systemctl' and sys.argv[1]=='is-active':
    sys.exit(0 if sys.argv[-1]=='NetworkManager.service' and os.environ['NM_ACTIVE']=='1' else 3)
"""
    for name in ["install", "ln", "rm", "systemctl", "nmcli", "python3"]:
        path = root / name
        path.write_text(stub)
        path.chmod(0o755)
    for active in ["0", "1"]:
        log = root / ("calls-" + active)
        subprocess.run(["bash", str(repo / "tools/install-release.sh")],
            env=dict(os.environ, PATH=str(root)+os.pathsep+os.environ["PATH"],
                     INSTALL_LOG=str(log), NM_ACTIVE=active), check=True)
        calls = [json.loads(line) for line in log.read_text().splitlines()]
        reload = ["nmcli", "general", "reload", "conf"]
        assert (reload in calls) == (active == "1"), calls
        if active == "1":
            config = next(i for i, args in enumerate(calls)
                          if args[0] == "install" and any(a.endswith("90-blueman-rs-unmanaged.conf") for a in args))
            assert calls.index(reload) > config
print("PASS: reload NetworkManager configuration after installation only when active")
