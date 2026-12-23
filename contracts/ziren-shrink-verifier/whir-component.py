#!/usr/bin/env python3
"""Write a fixture's `whir.component.bin` from its `whir-input.json`.

`export_fixture` leaves the input. A fixture without it, from an older export,
is left as it is: the two saved-component tests of `StackedWhirTest` then fail.

Usage: whir-component.py <fixture dir>
"""
import subprocess
import sys
import tempfile
from pathlib import Path


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__.split("Usage: ")[1].strip())
    root = Path(__file__).resolve().parent
    fixture = Path(sys.argv[1])
    capture = fixture / "whir-input.json"
    if not capture.is_file():
        print(f"no {capture}: export the fixture again for the WHIR component tests", file=sys.stderr)
        return
    with tempfile.TemporaryDirectory() as scratch:
        converted = Path(scratch) / "input.json"
        for script, source, target in [
            ("capture-to-whir-input.py", capture, converted),
            ("export-whir.py", converted, fixture / "whir.component.bin"),
        ]:
            subprocess.run([sys.executable, str(root / script), str(source), str(target)], check=True)


if __name__ == "__main__":
    main()
