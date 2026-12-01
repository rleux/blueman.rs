#!/usr/bin/python3
import importlib.util
import pathlib
import tempfile

script = pathlib.Path(__file__).resolve().parent.parent / "tools/install-profiles.py"
spec = importlib.util.spec_from_file_location("install_profiles", script)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
with tempfile.TemporaryDirectory(prefix="blueman-profile-install-") as directory:
    root = pathlib.Path(directory)
    source, destination, user = root/"source", root/"installed", root/"user"
    for folder in [source, destination, user]:
        folder.mkdir()
    (destination/"retired.kdl").write_text("old")
    (source/"current.kdl").write_text("new")
    (user/"custom.kdl").write_text("custom")
    module.publish(source, destination)
    assert [p.name for p in destination.iterdir()] == ["current.kdl"]
    assert (destination/"current.kdl").read_text() == "new"
    (source/"current.kdl").unlink()
    try:
        module.publish(source, destination)
        raise AssertionError("Empty packaged catalogue accepted")
    except ValueError:
        pass
    assert (destination/"current.kdl").read_text() == "new"
    (source/"current.kdl").write_text("upgrade")
    module.publish(source, destination)
    assert (destination/"current.kdl").read_text() == "upgrade"
    assert (user/"custom.kdl").read_text() == "custom"
    assert not list(root.glob(".profiles-*"))
print("PASS: profile upgrades remove retired files, preserve user overrides and retain the catalogue on failure")
