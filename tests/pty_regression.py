#!/usr/bin/env python3
"""Exercise pis against isolated tmux servers and a deterministic Pi stand-in."""
import errno
import fcntl
import json
import os
import pathlib
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest

BINARY = os.path.abspath(sys.argv.pop(1))


class Rig:
    def __init__(self, directory):
        self.root = pathlib.Path(directory)
        for name in ('sessions', 'bin', 'a', 'b', 'b/sub'):
            (self.root / name).mkdir()
        stub = self.root / 'bin/pi'
        stub.write_text('''#!/bin/sh
case " $* " in *' --list-models '*) exit 0;; esac
if [ -f "$PIS_TEST_ROOT/ready" ]; then printf 'PI fixture ready\\n'; fi
exec sleep 60
''')
        stub.chmod(0o755)
        self.env = {k: v for k, v in os.environ.items() if k not in ('TMUX', 'TMUX_PANE')}
        self.env.update(TERM='xterm-256color', TMUX_TMPDIR=directory, PIS_TEST_ROOT=directory,
                        PATH=f'{self.root}/bin:{os.environ["PATH"]}')
        self.clients = []

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.tmux('kill-server', check=False)
        try:
            self.wait(lambda: all(proc.poll() is not None for proc, _ in self.clients))
        finally:
            for proc, fd in self.clients:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
                os.close(fd)

    def tmux(self, *args, check=True):
        return subprocess.run(['tmux', '-L', 'pis', '-f', '/dev/null', *args], env=self.env,
                              capture_output=True, text=True, check=check).stdout

    def start(self, cwd='a'):
        attached = len(self.tmux('list-clients', check=False).splitlines())
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 35, 140, 0, 0))
        proc = subprocess.Popen([BINARY, '--session-dir', str(self.root / 'sessions')],
                                stdin=slave, stdout=slave, stderr=slave, cwd=self.root / cwd,
                                env=self.env)
        os.close(slave)
        self.clients.append((proc, master))
        self.wait(lambda: proc.poll() is not None or len(self.tmux('list-clients', check=False).splitlines()) > attached)
        return proc, master

    def wait(self, condition, timeout=4):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            for _, fd in self.clients:
                while select.select([fd], [], [], 0)[0]:
                    try:
                        if not os.read(fd, 65536):
                            break
                    except OSError as err:
                        if err.errno != errno.EIO:
                            raise
                        break
            result = condition()
            if result:
                return result
            time.sleep(.02)
        raise AssertionError(f'condition timed out; screen:\n{self.screen()}')

    def screen(self):
        return self.tmux('capture-pane', '-p', '-t', 'pis:', check=False)

    def see(self, text, timeout=4):
        self.wait(lambda: text in self.screen(), timeout)

    def send(self, *keys):
        self.tmux('send-keys', '-t', 'pis:', *keys)

    def session(self, text):
        path = self.root / 'sessions/session.jsonl'
        path.write_text(json.dumps({'type': 'session', 'cwd': str(self.root / 'a')}) + '\n')
        self.append(path, 'a', None, text)
        return path

    def append(self, path, entry, parent, text):
        with path.open('a') as file:
            file.write(json.dumps({'type': 'message', 'id': entry, 'parentId': parent,
                                   'message': {'role': 'user', 'content': text}}) + '\n')


class Regression(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix='pis-test-', dir='/tmp')
        self.addCleanup(self.directory.cleanup)

    def test_cancel_silent_start(self):
        with Rig(self.directory.name) as rig:
            rig.session('silent fixture')
            rig.start()
            rig.see('silent fixture')
            rig.send('Enter')
            rig.see('Opening session')
            rig.send('Escape')
            rig.see('Cancelled')
            self.assertEqual(rig.tmux('list-windows', '-t', 'pis', '-F', '#{window_name}').splitlines(), ['sessions'])

    def test_silent_start_times_out(self):
        with Rig(self.directory.name) as rig:
            rig.session('timeout fixture')
            rig.start()
            rig.see('timeout fixture')
            rig.send('Enter')
            rig.see('did not become ready', timeout=15)
            self.assertEqual(rig.tmux('list-windows', '-t', 'pis', '-F', '#{window_name}').splitlines(), ['sessions'])

    def test_recover_picker_without_killing_pi(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            rig.session('recovery fixture')
            rig.start()
            rig.see('recovery fixture')
            rig.send('Enter')
            rig.see('PI fixture ready')
            pi_id = rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()
            old_picker = rig.tmux('display-message', '-p', '-t', 'pis:sessions', '#{window_id}').strip()
            rig.tmux('kill-window', '-t', old_picker)
            _, fd = rig.start()
            rig.see('recovery fixture')
            new_picker = rig.tmux('display-message', '-p', '-t', 'pis:sessions', '#{window_id}').strip()
            self.assertNotEqual(old_picker, new_picker)
            self.assertEqual(rig.tmux('display-message', '-p', '-t', pi_id, '#{@pis-picker}').strip(), new_picker)
            rig.tmux('select-window', '-t', pi_id)
            rig.see('PI fixture ready')
            os.write(fd, b'\x11')
            rig.see('recovery fixture')

    def test_refresh_preview_when_file_is_appended(self):
        with Rig(self.directory.name) as rig:
            path = rig.session('first preview message')
            rig.start()
            rig.see('first preview message')
            rig.append(path, 'b', 'a', 'second preview must appear without moving')
            rig.see('second preview must appear without moving')

    def test_new_dialog_uses_reattach_directory(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            client, _ = rig.start()
            rig.see('No saved sessions.')
            rig.send('q')
            rig.wait(lambda: client.poll() is not None)
            rig.start('b')
            rig.see('No saved sessions.')
            rig.send('a')
            rig.see(f'{rig.root}/b')
            rig.send('C-u', 's', 'u', 'b', 'Enter')
            rig.see(f'{rig.root}/b/sub')
            rig.send('Enter')
            rig.see('PI fixture ready')
            cwd = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_current_path}').strip()
            self.assertEqual(pathlib.Path(cwd).resolve(), rig.root.resolve() / 'b/sub')


if __name__ == '__main__':
    unittest.main()
