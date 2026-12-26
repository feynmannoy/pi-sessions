#!/usr/bin/env python3
"""Time direct Yazi and a bare tmux popup without reading local Yazi settings."""
import fcntl
import os
import pathlib
import pty
import select
import shlex
import shutil
import struct
import subprocess
import tempfile
import termios
import time


def probe(mode, root):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 35, 140, 0, 0))
    env = {k: v for k, v in os.environ.items() if k not in ('TMUX', 'TMUX_PANE')}
    env.update(TERM='xterm-256color', YAZI_CONFIG_HOME=str(root / 'config'),
               XDG_STATE_HOME=str(root / 'state'), XDG_CACHE_HOME=str(root / 'cache'))
    tmux = ['tmux', '-S', str(root / 'tmux.sock'), '-f', '/dev/null']
    arguments = ['yazi', str(root)] if mode == 'direct' else tmux + [
        'new-session', '-s', 'probe', 'printf "PIS_PROBE_SHELL\\n"; exec sleep 30',
    ]
    process = subprocess.Popen(arguments, cwd=root, stdin=slave, stdout=slave, stderr=slave,
                               env=env, start_new_session=True)
    os.close(slave)
    output = bytearray()
    # Supply the reports an xterm-compatible client normally sends after probes.
    responses = {b'\x1b[5n': b'\x1b[0n', b'\x1b[6n': b'\x1b[1;1R',
                 b'\x1b[c': b'\x1b[?1;2c', b'\x1b[0c': b'\x1b[?1;2c',
                 b'\x1b[>c': b'\x1b[>0;370;0c'}
    sent = dict.fromkeys(responses, 0)

    def wait_for(predicate):
        end = time.monotonic() + 8
        while time.monotonic() < end:
            if select.select([master], [], [], .02)[0]:
                try:
                    output.extend(os.read(master, 65536))
                except OSError:
                    if process.poll() is None:
                        raise
            for query, answer in responses.items():
                count = output.count(query)
                if count > sent[query] and process.poll() is None:
                    os.write(master, answer * (count - sent[query]))
                    sent[query] = count
            if predicate():
                return time.monotonic()
        raise RuntimeError(f'{mode}: timed out; PTY tail: {bytes(output[-500:])!r}')

    start = time.monotonic()
    popup = None
    try:
        if mode != 'direct':
            wait_for(lambda: b'PIS_PROBE_SHELL' in output)
            start = time.monotonic()
            launch = 'env -u TMUX -u TMUX_PANE yazi' if mode == 'popup-plain' else 'yazi'
            popup = subprocess.Popen(tmux + ['display-popup', '-E', '-w', '90%', '-h', '90%',
                                             '-d', str(root), f'exec {launch} {shlex.quote(str(root))}'],
                                     env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        ready = wait_for(lambda: b'yazi-probe-marker' in output)
        cutoff = len(output)
        os.write(master, b'q')
        sent_quit = time.monotonic()
        closed = wait_for(lambda: process.poll() is not None if mode == 'direct'
                          else b'PIS_PROBE_SHELL' in output[cutoff:])
        return round(1000 * (ready - start)), round(1000 * (closed - sent_quit))
    finally:
        if mode != 'direct':
            subprocess.run(tmux + ['kill-server'], env=env, capture_output=True, timeout=2)
        if popup is not None:
            popup.wait(timeout=2)
        if process.poll() is None:
            process.kill()
        process.wait(timeout=2)
        os.close(master)


if __name__ == '__main__':
    if not all(shutil.which(name) for name in ('yazi', 'tmux')):
        raise SystemExit('Requires yazi and tmux in PATH.')
    for name in ('direct', 'popup', 'popup-plain'):
        with tempfile.TemporaryDirectory(prefix='pis-yazi-', dir='/tmp') as directory:
            root = pathlib.Path(directory)
            (root / 'yazi-probe-marker').touch()
            ready, closed = probe(name, root)
            print(f'{name}: first content {ready} ms, quit {closed} ms')
