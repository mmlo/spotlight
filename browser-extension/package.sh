#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
destination=${1:-spotlight-history-extension.zip}
python3 - "$root" "$destination" <<'PY'
import os
import sys
import tempfile
import zipfile
from pathlib import Path

root, output = map(Path, sys.argv[1:])
files = ("manifest.json", "worker.js", "history.js", "popup.html",
         "popup.css", "popup.js", "icons/icon-16.png", "icons/icon-32.png",
         "icons/icon-48.png", "icons/icon-128.png")
if output.suffix.lower() != ".zip":
    raise SystemExit("O destino precisa terminar em .zip.")
with tempfile.NamedTemporaryFile(dir=output.parent, delete=False) as temp:
    pending = Path(temp.name)
try:
    with zipfile.ZipFile(pending, "w", compression=zipfile.ZIP_DEFLATED,
                         compresslevel=9) as archive:
        for relative in sorted(files):
            entry = zipfile.ZipInfo(relative, (1980, 1, 1, 0, 0, 0))
            entry.create_system = 3
            entry.external_attr = 0o100644 << 16
            archive.writestr(entry, (root / relative).read_bytes(),
                             compress_type=zipfile.ZIP_DEFLATED)
    os.replace(pending, output)
finally:
    pending.unlink(missing_ok=True)
print(output)
PY
