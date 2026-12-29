"""No-display failure paths of the native picker, using temporary fake siblings only."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess as sp
import tempfile
import textwrap
import time

from workspace import gone


def test(root, source):
    viewer = root/'ottiri'
    host = root/'ottirid'
    shutil.copy2(source, viewer)
    home = root/'home'
    home.mkdir(mode=0o700)
    env = dict(PATH='/usr/bin:/bin', HOME=str(home), LD_LIBRARY_PATH=os.getenv('LD_LIBRARY_PATH', ''),
               XDG_RUNTIME_DIR=str(root/'run'))
    def launch(profile, expected):
        result = sp.run([viewer, '--profile', profile], env=env, cwd=root,
                        timeout=20, text=True, capture_output=True)
        log = profile/'xdg/state/ottirid.log'
        diagnostics = result.stderr + (log.read_text() if log.is_file() else '')
        assert result.returncode != 0 and expected in result.stderr, diagnostics

    launch(root/'missing', 'Missing ottirid')
    host.write_text('#!/bin/sh\nexit 12\n')
    host.chmod(0o700)
    launch(root/'early', 'Host startup failed')
    host.write_text('#!/bin/sh\necho "ERROR cannot start: cannot read the saved Terminals" >&2\nexit 1\n')
    launch(root/'told', 'Host startup failed: cannot read the saved Terminals')
    launch(home, 'separate profile')
    assert not list(home.iterdir())
    launch(home/'.ottiri', 'separate profile')
    assert not (home/'.ottiri').exists()
    host.write_text('#!/bin/sh\necho $$ > child.pid\nexec /bin/sleep 25\n')
    started = time.monotonic()
    launch(root/'late', 'Host startup timed out')
    assert 9 <= time.monotonic()-started < 18
    child = int((root/'late/xdg/state/child.pid').read_text())
    assert gone(child), 'timed-out Host was not reaped'

    host.write_text(textwrap.dedent(r'''
        #!/usr/bin/python3
        import os
        import socket
        import sys
        import time
        from pathlib import Path

        root = Path(sys.argv[sys.argv.index('--profile') + 1])
        state = root/'xdg/state'
        runtime = root/'xdg/runtime'
        endpoint_dir = root/'home/.ottiri/run'
        endpoint_dir.mkdir(parents=True, exist_ok=True)
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        socket_path = runtime/'ottirid.sock'
        listener.bind(str(socket_path))
        listener.listen(1)
        pid = os.getpid()
        executable = Path('/proc/self/exe')
        if sys.platform == 'darwin':
            import ctypes
            path = ctypes.create_string_buffer(4096)
            ctypes.CDLL(None).proc_pidpath(pid, path, 4096)
            executable = Path(path.value.decode())
        executable = executable.stat()
        (state/'host.identity').write_text(
            f'{pid} {executable.st_dev} {executable.st_ino}\n'
        )
        (state/'child.pid').write_text(f'{pid}\n')
        (endpoint_dir/'daemon.endpoint').write_text(f'{pid}\n{socket_path}\n')
        connection, _ = listener.accept()
        (state/'accepted').write_text('yes\n')
        time.sleep(25)
    ''').lstrip())
    host.chmod(0o700)
    started = time.monotonic()
    launch(root/'silent', 'Host startup timed out')
    assert 9 <= time.monotonic()-started < 18
    state = root/'silent/xdg/state'
    assert (state/'accepted').read_text() == 'yes\n'
    child = int((state/'child.pid').read_text())
    assert gone(child), 'silent Host was not reaped'
    print('PASS: missing, early-exit, HOME refusal, bounded silent handshake, timeout and child reaping')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable assertions')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    with tempfile.TemporaryDirectory(prefix='o1-fail-', dir=Path('/tmp').resolve()) as tmp:
        test(Path(tmp), parser.parse_args().viewer.resolve(strict=True))
