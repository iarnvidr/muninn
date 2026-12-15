#!/usr/bin/env python3
"""Publish the validated, private receipt directory in one no-replace rename."""
from contextlib import suppress
import ctypes
import os
from pathlib import Path
import stat
import sys


def promote(stage, destination):
    if stage.parent != destination.parent or stage == destination:
        raise ValueError('receipt must be staged beside its destination')
    libc = ctypes.CDLL(None, use_errno=True)
    if sys.platform == 'darwin':
        rename = libc.renameatx_np
        flags = 0x00000004  # RENAME_EXCL (Darwin)
    elif sys.platform == 'linux':
        rename = libc.renameat2
        flags = 1  # RENAME_NOREPLACE (Linux hosted regression checks)
    else:
        raise NotImplementedError
    rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    rename.restype = ctypes.c_int

    # Both names are resolved inside the same parent; this assumes a trusted
    # runner-owned parent. Never fall back to a check-then-rename or to copying.
    parent = os.open(stage.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        mode = os.stat(stage.name, dir_fd=parent, follow_symlinks=False).st_mode
        if not stat.S_ISDIR(mode) or stat.S_IMODE(mode) != 0o700:
            raise ValueError('expected a private staging directory')
        if rename(parent, os.fsencode(stage.name), parent, os.fsencode(destination.name), flags):
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error))
    finally:
        # A read-only directory descriptor is not a durability gate. The
        # helper exits immediately; don't report failure after a committed rename.
        with suppress(OSError):
            os.close(parent)


if __name__ == '__main__':
    try:
        promote(Path(sys.argv[1]), Path(sys.argv[2]))
    except (OSError, ValueError, AttributeError, NotImplementedError):
        raise SystemExit('FAIL: could not promote updater smoke receipt') from None
