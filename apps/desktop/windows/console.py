"""Microsoft's console for the Terminals on Windows: conpty.dll and OpenConsole.exe (MIT license).

    python console.py FOLDER

puts both beside ottirid.exe in FOLDER. Without them the Host uses the older console of the system.
"""
import hashlib
import io
from pathlib import Path
import sys
from urllib.request import urlopen
import zipfile

VERSION = '1.25.261218001'
SHA256 = '86e2d70f26646b6d717471d31d3c66651de9c2d96fd3e893a798e1682c9054ed'
NAME = 'microsoft.windows.console.conpty'
FILES = ['runtimes/win-x64/native/conpty.dll', 'build/native/runtimes/x64/OpenConsole.exe']


def main(folder):
    note = folder/'conpty.version'
    if note.exists() and note.read_text() == SHA256 and all((folder/Path(name).name).exists() for name in FILES):
        return
    url = f'https://api.nuget.org/v3-flatcontainer/{NAME}/{VERSION}/{NAME}.{VERSION}.nupkg'
    with urlopen(url, timeout=60) as answer:
        package = answer.read()
    if hashlib.sha256(package).hexdigest() != SHA256:
        sys.exit(f'{url} is not the package that this source names')
    with zipfile.ZipFile(io.BytesIO(package)) as package:
        for name in FILES:
            (folder/Path(name).name).write_bytes(package.read(name))
    note.write_text(SHA256)


if __name__ == '__main__':
    main(Path(sys.argv[1]))
