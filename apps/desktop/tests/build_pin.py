"""Linux Host build pin: use only locally built test binaries and fresh homes."""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess as sp
import tempfile

from pair import state_of, stop, wait_for


def run(tmp, binary):
    user = tmp/'user'
    user.mkdir(mode=0o700)
    env = dict(PATH='/usr/bin:/bin', HOME=str(user), XDG_RUNTIME_DIR=str(user),
               LD_LIBRARY_PATH=os.getenv('LD_LIBRARY_PATH', ''))
    profile = tmp/'profile'
    pin = profile/'xdg/state/host.build'
    endpoint = state_of(profile/'home')/'run/daemon.endpoint'
    installed = tmp/'ottirid'

    def launch():
        child = sp.Popen([installed, '--profile', profile, 'serve'], env=env, cwd=tmp)
        try:
            wait_for(lambda: endpoint.exists() and endpoint.read_text().startswith(f'{child.pid}\n'),
                     'endpoint', child)
        finally:
            stop(child)
        assert child.returncode == 0

    def refused(root):
        target_identity = root/'xdg/state/host.identity'
        existing = target_identity.read_bytes()
        result = sp.run([installed, '--profile', root, 'serve'], env=env, cwd=tmp,
                        timeout=15, capture_output=True)
        assert result.returncode and b'cannot use this profile' in result.stderr, result
        assert target_identity.read_bytes() == existing
        assert not (state_of(root/'home')/'run/daemon.endpoint').exists()

    shutil.copy2(binary, installed)
    launch()
    saved = pin.read_bytes()
    assert hashlib.sha256(binary.read_bytes()).hexdigest().encode() in saved
    shutil.copy2(binary, tmp/'reinstall')
    assert not installed.samefile(tmp/'reinstall')
    os.replace(tmp/'reinstall', installed)
    launch()
    assert pin.read_bytes() == saved
    copied = tmp/'copy'
    shutil.copytree(profile, copied)
    refused(copied)
    # A trailing byte changes the image digest but not the ELF load segments.
    with installed.open('ab') as out:
        out.write(b'X')
    refused(profile)
    assert pin.read_bytes() == saved
    shutil.copy2(binary, installed)
    pin.write_bytes(b'broken')
    refused(profile)
    pin.unlink()
    refused(profile)
    print('PASS: identical reinstall accepted, moved state, changed executable, corrupt and missing pin refused')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable assertions')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('daemon', type=Path)
    with tempfile.TemporaryDirectory(prefix='o1-pin-', dir=Path('/tmp').resolve()) as tmp:
        run(Path(tmp), parser.parse_args().daemon.resolve(strict=True))
