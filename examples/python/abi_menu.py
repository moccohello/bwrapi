"""Lists the game's open menu screens and their controls, or presses one: python abi_menu.py <game pid> [<screen> <control id>]"""

import sys

from bwrapi import native

abi = native.abi

with native.Session.open(int(sys.argv[1])) as session:
    if len(sys.argv) == 4:
        outcome = session.menu_press(sys.argv[2], int(sys.argv[3])).wait(10_000)
        sys.exit(0 if outcome.state == abi.RESULT_OK else f"the press failed: {outcome.message}")
    for row in session.menu_read():
        text = row.text.decode(errors="replace")
        if row.flags & abi.MENU_FLAG_SCREEN:
            print(f"screen {row.screen.decode()}")
            continue
        state = ("" if row.flags & abi.MENU_FLAG_VISIBLE else " hidden") + (" disabled" if row.flags & abi.MENU_FLAG_DISABLED else "")
        print(f"  {row.id}: {text!r}{state}")
        for index in range(row.entries):
            print(f"      {index}: {session.menu_entry(row.screen.decode(), row.id, index)!r}")
