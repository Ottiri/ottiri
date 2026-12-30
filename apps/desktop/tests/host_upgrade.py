"""Explicit offline Host upgrade and rollback between two real builds.

Uses only new temporary profiles, synthetic homes and loopback service addresses.
Usage: host_upgrade.py [ORIGINAL_OTTIRID] CANDIDATE_OTTIRID
Without an original it is the same code with other bytes.
"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import tempfile
import uuid

from pair import state_of, wait_for
from host_client import (HOST, ProtocolClient, copy_profile, endpoint_record,
                          file_sha256, isolated_env, start_host, stop_group, tree_snapshot)
from workspace import WINDOWS, installed, program, rebuild

if WINDOWS:
    import msvcrt
    import win
else:
    import fcntl

FLOOR = 9_000_000_000_000


@contextlib.contextmanager
def locked(file):
    """As a program holds it that works with the profile."""
    with file.open('r+') as held:
        if WINDOWS:
            # A lock keeps others from reading there. The one of a program is over every place.
            os.lseek(held.fileno(), 1 << 30, os.SEEK_SET)
            msvcrt.locking(held.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            fcntl.flock(held, fcntl.LOCK_EX)
        yield


def run(tmp, original, candidate):
    user, runtime, project = (tmp/n for n in ('user', 'runtime', 'project'))
    for folder in (user, runtime, project):
        folder.mkdir(mode=0o700)
    env = isolated_env(user, runtime)
    profile = tmp/'profile'
    state = profile/'xdg/state'
    host = None

    def records():
        return state_of(profile/'home')/'daemon/terminals.json'

    def command(folder, *args, root=profile, **extra):
        return sp.run([folder/HOST, '--profile', root, *args], env=env | extra, cwd=tmp,
                      timeout=20, capture_output=True, text=True)

    def ok(folder, *args):
        result = command(folder, *args)
        assert result.returncode == 0, result
        return result.stdout

    def refused(folder, *args, why, root=profile):
        # Taking the empty lock file is the one trace a refusal may leave.
        def content():
            return [e for e in tree_snapshot(root) if e[0] != 'xdg/state/.host.ring.lock']
        before = content()
        result = command(folder, *args, root=root)
        assert result.returncode == 1 and why in result.stderr, result
        assert content() == before, 'a refusal changed the profile'

    def client(process):
        _, path = endpoint_record(state_of(profile/'home')/'run/daemon.endpoint', process)
        return ProtocolClient(path)

    def open_shell(process):
        uid = uuid.uuid4()
        connection = client(process)
        try:
            connection.open_shell(uid, project)
        finally:
            connection.close()
        return str(uid)

    def shell_answers(process, uid):
        receipt = project/uuid.uuid4().hex
        connection = client(process)
        try:
            connection.request(1, dict(t='term.attach', terminal=uid))
            connection.input(2, uid, f'echo $$ > {receipt}\r')
            return int(wait_for(lambda: receipt.exists() and receipt.read_text().strip(),
                                'shell receipt', process))
        finally:
            connection.close()

    def saved():
        return {t['terminal']: t for t in json.loads(records().read_text())['terminals']}

    upgrade = ('upgrade', '--from', original/HOST)
    rollback = ('rollback', '--to', original/HOST)
    third = tmp/'third'
    third.mkdir()
    installed(candidate/HOST, third)
    rebuild(third/HOST)
    to_third = ('upgrade', '--from', candidate/HOST)

    def superseded():
        """The original command never serves again itself: it refuses, or starts the build moved to."""
        host = sp.Popen([original/HOST, '--profile', profile, 'serve'], env=env, cwd=tmp,
                        stderr=sp.PIPE, text=True, start_new_session=True)
        endpoint = state_of(profile/'home')/'run/daemon.endpoint'

        def serves():
            with contextlib.suppress(OSError, ValueError, IndexError):
                pid = int(endpoint.read_text().splitlines()[0])
                # On Windows the build moved to is a program of its own.
                return pid in ([host.pid, *win.below(host.pid)] if WINDOWS else [host.pid]) and pid
        try:
            wait_for(lambda: host.poll() is not None or serves(), 'a refusal or the newer Host')
            if host.poll() is None:
                assert program(serves()) == candidate/HOST
            else:
                assert host.returncode == 1 and 'cannot use this profile' in host.stderr.read()
        finally:
            stop_group(host)

    def interrupted(folder, args, before):
        """Die just before a file is replaced. Debug builds only: False when absent."""
        old = (state/'host.build').read_bytes()
        result = command(folder, *args, OTTIRID_TEST_DIE_BEFORE=before)
        if b'OTTIRID_TEST_DIE_BEFORE' not in (folder/HOST).read_bytes():
            assert result.returncode == 0, result
            return False
        assert result.returncode == 86, result
        assert (state/'host.build').read_bytes() == old, 'pin moved before the upgrade record'
        return True

    try:
        missing = tmp/'missing'
        result = command(candidate, *upgrade, root=missing)
        assert result.returncode == 1 and 'cannot inspect profile root' in result.stderr, result
        assert not missing.exists(), 'upgrade must never create a profile'

        host, _, _ = start_host(original, profile, env, tmp)
        kept, ended = open_shell(host), open_shell(host)
        first_pid = shell_answers(host, kept)
        live = command(candidate, *upgrade)
        assert live.returncode == 1 and 'already live' in live.stderr, live
        assert shell_answers(host, kept) == first_pid
        print('PASS: a live Host refuses the upgrade and keeps its shell')
        stop_group(host)
        assert set(saved()) == {kept, ended}

        refused(candidate, 'serve', why='cannot use this profile')
        refused(candidate, *rollback, why='already uses the --to build')
        refused(candidate, 'upgrade', '--from', candidate/HOST, why='same build')
        stranger = tmp/'stranger'
        shutil.copy2(original/HOST, stranger)
        rebuild(stranger)
        refused(candidate, 'upgrade', '--from', stranger, why='not pinned to the --from build')
        copied = tmp/'copy'
        copy_profile(profile, copied)
        refused(candidate, *upgrade, why='not pinned to the --from build', root=copied)
        good = records().read_bytes()
        for broken, why in ((b'{broken', 'unreadable Host records'),
                            (good.replace(b'"version": 1', b'"version": 2', 1), 'format 2')):
            assert broken != good
            records().write_bytes(broken)
            refused(candidate, *upgrade, why=why)
        # Rights this build cannot read must not be dropped by the next save.
        content = json.loads(good)
        content['terminals'][0]['rights'] = dict(control=True, links=[dict(future=1)])
        records().write_text(json.dumps(content))
        refused(candidate, *upgrade, why='would drop')
        content['terminals'][0]['rights'] = dict(control=True)
        content['terminals'][0]['futureFence'] = 1
        records().write_text(json.dumps(content))
        refused(candidate, *upgrade, why='would drop')
        del content['terminals'][0]['futureFence']
        records().write_text(json.dumps(content))
        granted = records().read_bytes()
        ok(candidate, *upgrade)
        ok(candidate, *rollback)
        assert records().read_bytes() == granted, 'known rights changed'
        records().write_bytes(good)
        print('PASS: wrong build, moved profile, and unreadable or newer records refused unchanged')

        crash = interrupted(candidate, upgrade, 'host.upgrade.')
        if crash:
            assert interrupted(candidate, upgrade, 'host.build')
            host, _, _ = start_host(original, profile, env, tmp)
            shell_answers(host, kept)
            stop_group(host)
            ok(candidate, *upgrade)
        assert set(saved()) == {kept, ended}
        superseded()
        refused(candidate, *upgrade, why='already uses this build')
        print('PASS: interrupted upgrade stays on the original build and can be repeated' if crash
              else 'SKIP: interruption needs a debug candidate')

        host, _, _ = start_host(candidate, profile, env, tmp)
        assert shell_answers(host, kept) != first_pid, 'a restart cannot preserve the process'
        connection = client(host)
        try:
            connection.request(3, dict(t='term.close', terminal=ended))
        finally:
            connection.close()
        added = open_shell(host)
        wait_for(lambda: set(saved()) == {kept, added}, 'records after End', host)
        live = command(candidate, *rollback)
        assert live.returncode == 1 and 'already live' in live.stderr, live
        stop_group(host)

        superseded()
        # A fence advanced by the new build must not move backwards.
        content = json.loads(records().read_text())
        for terminal in content['terminals']:
            terminal['promptIdFloor'] = FLOOR
        records().write_text(json.dumps(content))
        before = records().read_bytes()
        gone = tmp/'deleted-build'
        said = command(candidate, 'rollback', '--to', gone).stderr
        assert 'No such file' in said or 'cannot find the file' in said, said
        refused(candidate, 'rollback', '--to', third/HOST, why='not upgraded from')
        # An interrupted or completed second upgrade keeps the first rollback available.
        if crash:
            for name in ('host.upgrade.', 'host.build'):
                assert interrupted(third, to_third, name)
        ok(third, *to_third)
        refused(third, *rollback, why='not upgraded from')
        ok(third, 'rollback', '--to', candidate/HOST)
        paired = state/'host.enrollment'
        paired.write_bytes(b'ottiri-enrollment-v1\nws://127.0.0.1:9\n')
        paired.chmod(0o600)
        # A pairing that runs beside a stopped Host keeps the build where it is.
        with locked(state/'.host.ring.lock'):
            for folder, args in ((candidate, rollback), (third, to_third)):
                refused(folder, *args, why='pairing or build change')
            refused(candidate, 'pair', '--relay', 'ws://127.0.0.1:9', why='Another ottirid pair command')
        # A pairing that never succeeded does not block going back.
        if crash:
            assert interrupted(candidate, rollback, 'host.build')
        report = ok(candidate, *rollback)
        assert records().read_bytes() == before, 'rollback rewound Host records'
        assert f'not restored: {ended}' in report and kept not in report, report
        refused(candidate, 'serve', why='cannot use this profile')
        refused(candidate, *rollback, why='already uses the --to build')

        host, _, _ = start_host(original, profile, env, tmp)
        shell_answers(host, kept)
        shell_answers(host, added)
        assert set(saved()) == {kept, added}, 'an ended session came back'
        assert all(t['promptIdFloor'] >= FLOOR for t in saved().values())
        stop_group(host)
        ok(candidate, *upgrade)
        ok(candidate, *rollback)
        print('PASS: rollback keeps current sessions and fences; the ended session stays ended')

    finally:
        stop_group(host)


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable assertions')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('original', type=Path, nargs='?')
    parser.add_argument('candidate', type=Path)
    options = parser.parse_args()
    binaries = [p.resolve(strict=True) for p in (options.original or options.candidate, options.candidate)]
    with tempfile.TemporaryDirectory(prefix='o1-up-', dir=Path('/tmp').resolve()) as tmp:
        tmp = win.ShellPath(tmp) if WINDOWS else Path(tmp)
        pairs = []
        for name, binary in zip(('original', 'candidate'), binaries):
            (tmp/name).mkdir()
            installed(binary, tmp/name)
            pairs.append(tmp/name)
        if not options.original:
            rebuild(pairs[0]/HOST, 'first-build')
        assert file_sha256(pairs[0]/HOST) != file_sha256(pairs[1]/HOST), 'use two different builds'
        run(tmp, *pairs)
