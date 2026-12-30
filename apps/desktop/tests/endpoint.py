"""The connection to a Host: a socket, or a named pipe on Windows. It speaks the words of a socket."""
import io
import os
import shutil
import socket
from pathlib import Path

WINDOWS = os.name == 'nt'


class Pipe:
    def __init__(self, path):
        import _winapi
        self.api = _winapi
        name = '\\\\.\\pipe\\ottiri-' + str(path).replace('\\', '/')
        while True:
            try:
                self.handle = _winapi.CreateFile(name, _winapi.GENERIC_READ | _winapi.GENERIC_WRITE, 0, _winapi.NULL,
                                                 _winapi.OPEN_EXISTING, _winapi.FILE_FLAG_OVERLAPPED, _winapi.NULL)
                break
            except OSError as error:
                if error.winerror != _winapi.ERROR_PIPE_BUSY:
                    raise
                _winapi.WaitNamedPipe(name, 5000) # another one was faster; this raises when none gets free
        self.seconds = None

    def settimeout(self, seconds):
        self.seconds = seconds

    def finish(self, operation, error):
        if error == self.api.ERROR_IO_PENDING:
            wait = self.api.INFINITE if self.seconds is None else int(self.seconds * 1000)
            if self.api.WaitForSingleObject(operation.event, wait) != self.api.WAIT_OBJECT_0:
                operation.cancel()
                raise TimeoutError('the Host does not answer')
        return operation.GetOverlappedResult(True)[0]

    def sendall(self, data):
        while data:
            data = data[self.finish(*self.api.WriteFile(self.handle, data, overlapped=True)):]

    def recv(self, size):
        try:
            operation, error = self.api.ReadFile(self.handle, size, overlapped=True)
            count = self.finish(operation, error)
        except (BrokenPipeError, ConnectionResetError):
            return b''
        return bytes(operation.getbuffer())[:count]

    def makefile(self, _mode):
        return io.BufferedReader(Reader(self))

    def close(self):
        if self.handle:
            self.api.CloseHandle(self.handle)
            self.handle = None

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


class Reader(io.RawIOBase):
    def __init__(self, pipe):
        self.pipe = pipe

    def readable(self):
        return True

    def readinto(self, buffer):
        data = self.pipe.recv(len(buffer))
        buffer[:len(data)] = data
        return len(data)


def connect(path, seconds=None):
    """OSError while nobody serves it."""
    if WINDOWS:
        link = Pipe(path)
    else:
        link = socket.socket(socket.AF_UNIX)
    link.settimeout(seconds)
    if not WINDOWS:
        try:
            link.connect(str(path))
        except OSError:
            link.close()
            raise
    return link


def reachable(path):
    """The connection as soon as there is one."""
    try:
        return connect(path)
    except OSError:
        return None


def own_environment(home):
    """Only what a program needs to run, with a home of its own."""
    if not WINDOWS:
        kept = {key: os.environ[key] for key in ('PATH', 'LD_LIBRARY_PATH') if key in os.environ}
        return kept | {'HOME': str(home), 'SHELL': '/bin/sh', 'LANG': 'C.UTF-8'}
    names = ('PATH', 'PATHEXT', 'SYSTEMROOT', 'SYSTEMDRIVE', 'WINDIR', 'COMSPEC', 'TEMP', 'TMP', 'USERNAME', 'USERDOMAIN',
             'COMPUTERNAME', 'PROGRAMFILES', 'PROGRAMFILES(X86)', 'PROGRAMDATA', 'PSMODULEPATH', 'PROCESSOR_ARCHITECTURE',
             'NUMBER_OF_PROCESSORS')
    kept = {key: os.environ[key] for key in names if key in os.environ}
    return kept | {'USERPROFILE': str(home), 'APPDATA': str(home/'AppData/Roaming'), 'LOCALAPPDATA': str(home/'AppData/Local')}


def installed(daemon, folder):
    """A copy of the Host in `folder`, on Windows with the console that lies beside it."""
    for name in 'conpty.dll', 'OpenConsole.exe':
        if (beside := Path(daemon).with_name(name)).exists():
            shutil.copy2(beside, folder/name)
    return Path(shutil.copy2(daemon, folder/Path(daemon).name))
