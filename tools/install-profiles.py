#!/usr/bin/python3
"""Atomically replace the installer-managed device catalogue on Linux."""
import ctypes
import os
import pathlib
import shutil
import sys
import tempfile


def publish(source, destination):
    files = sorted(source.glob("*.kdl"))
    if not files:
        raise ValueError("The packaged device catalogue is empty")
    destination.parent.mkdir(parents=True, exist_ok=True)
    stage = pathlib.Path(tempfile.mkdtemp(prefix=".profiles-", dir=destination.parent))
    try:
        stage.chmod(0o755)
        for source_file in files:
            target = stage / source_file.name
            shutil.copyfile(source_file, target)
            target.chmod(0o644)
        if os.path.lexists(destination):
            # Exchange complete directories so readers always see one catalogue.
            rename = ctypes.CDLL(None, use_errno=True).renameat2
            rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
            rename.restype = ctypes.c_int
            if rename(-100, os.fsencode(stage), -100, os.fsencode(destination), 2) != 0:
                code = ctypes.get_errno()
                raise OSError(code, os.strerror(code), str(destination))
        else:
            stage.rename(destination)
    finally:
        if stage.is_symlink():
            stage.unlink()
        elif stage.is_dir():
            shutil.rmtree(stage)
        elif stage.exists():
            stage.unlink()


if __name__ == "__main__":
    publish(pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]))
