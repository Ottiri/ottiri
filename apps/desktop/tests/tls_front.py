#!/usr/bin/env python3
"""TLS in front of a local Relay, with the delay of a real connection:
tls_front.py LISTENER_FD (on Windows: PORT) CERTIFICATE KEY RELAY_PORT DELAY_MS COUNT. The file COUNT holds how many messages
came from devices, counted like the hosted Relay's daily limit. A file `rate` beside it slows the line down to that
many bits per second in each direction."""
import asyncio
import contextlib
from pathlib import Path
import socket
import ssl
import sys


class Counter:
    """The messages in one direction of a WebSocket. A keepalive does not count."""
    total = 0

    def __init__(self):
        self.data, self.open = bytearray(), False

    def feed(self, data):
        self.data += data
        if not self.open:
            head = self.data.find(b'\r\n\r\n')
            if head < 0:
                return
            del self.data[:head + 4]
            self.open = True
        while len(self.data) >= 14 or (len(self.data) >= 6 and self.data[1] & 127 < 126):
            size, start = self.data[1] & 127, 2
            if size > 125:
                start = 4 if size == 126 else 10
                size = int.from_bytes(self.data[2:start])
            end = start + 4 + size
            if len(self.data) < end:
                return
            if self.data[0] & 15 in (1, 2):
                mask, body = self.data[start:start + 4], self.data[start + 4:end]
                ping = size == 12 and bytes(b ^ mask[i % 4] for i, b in enumerate(body)) == b'{"t":"ping"}'
                Counter.total += not ping
            del self.data[:end]


def rate():
    try:
        return int(Path(sys.argv[-1]).with_name('rate').read_text())
    except (OSError, ValueError):
        return 0


async def carry(reader, writer, delay, counter=None):
    """Everything arrives in order and `delay` seconds late. On the way is at most 256 KB, as on a real line."""
    loop, queue = asyncio.get_running_loop(), asyncio.Queue(16)

    async def take():
        with contextlib.suppress(OSError):
            while data := await reader.read(16384):
                if counter:
                    counter.feed(data)
                await queue.put((loop.time() + delay, data))
        await queue.put((loop.time() + delay, b''))
    taking = asyncio.create_task(take())
    try:
        while True:
            due, data = await queue.get()
            await asyncio.sleep(max(0, due - loop.time()))
            if not data:
                return
            writer.write(data)
            await writer.drain()
            if slow := rate():
                await asyncio.sleep(len(data) * 8 / slow)
    except OSError:
        pass
    finally:
        taking.cancel()


async def main():
    number, certificate, key, port, delay, count = sys.argv[1:]
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(certificate, key)

    async def serve(reader, writer):
        behind = None
        try:
            for option in (socket.SO_RCVBUF, socket.SO_SNDBUF):
                writer.get_extra_info('socket').setsockopt(socket.SOL_SOCKET, option, 128 * 1024)
            there, behind = await asyncio.open_connection('127.0.0.1', int(port))
            ways = [asyncio.create_task(carry(reader, behind, int(delay)/1000, Counter())),
                    asyncio.create_task(carry(there, writer, int(delay)/1000))]
            # One closed direction ends the connection: a WebSocket has no half.
            await asyncio.wait(ways, return_when=asyncio.FIRST_COMPLETED)
            for way in ways:
                way.cancel()
        except OSError:
            pass
        finally:
            for end in (writer, behind):
                if end:
                    end.close()
    windows = sys.platform == 'win32'
    listener = socket.create_server(('127.0.0.1', int(number))) if windows else socket.socket(fileno=int(number))
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 128 * 1024)
    server = await asyncio.start_server(serve, sock=listener, ssl=context)
    async with server:
        told = open(count, 'w')
        while True:
            # Of one length and in place: a reader finds no empty file.
            told.seek(0)
            told.write(f'{Counter.total:12}')
            told.flush()
            await asyncio.sleep(.5)

asyncio.run(main())
