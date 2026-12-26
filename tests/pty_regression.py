#!/usr/bin/env python3
"""Exercise pis against isolated tmux servers and a deterministic Pi stand-in."""
import errno
import fcntl
import json
import os
import pathlib
import pty
import select
import shutil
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
printf '%s\\n' "$@" > "$PIS_TEST_ROOT/pi-args"
if [ -f "$PIS_TEST_ROOT/ready" ]; then printf 'PI fixture ready\\n'; fi
exec sleep 60
''')
        stub.chmod(0o755)
        self.env = {k: v for k, v in os.environ.items() if k not in ('TMUX', 'TMUX_PANE')}
        self.env.update(TERM='xterm-256color', TMUX_TMPDIR=directory, PIS_TEST_ROOT=directory,
                        PATH=f'{self.root}/bin:{os.environ["PATH"]}')
        self.clients = []
        self.output = {}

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
        self.output[master] = bytearray()
        self.wait(lambda: proc.poll() is not None or len(self.tmux('list-clients', check=False).splitlines()) > attached)
        return proc, master

    def wait(self, condition, timeout=4):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            for _, fd in self.clients:
                while select.select([fd], [], [], 0)[0]:
                    try:
                        data = os.read(fd, 65536)
                        if not data:
                            break
                        self.output[fd].extend(data)
                    except OSError as err:
                        if err.errno != errno.EIO:
                            raise
                        break
            result = condition()
            if result:
                return result
            time.sleep(.02)
        recent = [bytes(output[-1400:]) for output in self.output.values()]
        raise AssertionError(f'condition timed out; screen:\n{self.screen()}\nterminal tail: {recent!r}')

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
            os.write(fd, b'\x0c')
            rig.see('recovery fixture')

    def test_reattach_replaces_outdated_picker_without_killing_pi(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            rig.session('upgrade fixture')
            _, fd = rig.start()
            rig.see('upgrade fixture')
            picker = rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()
            rig.send('Enter')
            rig.see('PI fixture ready')
            pi_id = rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()
            rig.tmux('detach-client')
            rig.wait(lambda: rig.clients[0][0].poll() is not None)
            rig.tmux('set-option', '-wu', '-t', picker, '@pis-picker-ui')
            for key in ('M-q', 'M-r', 'M-s', 'M-o', 'M-e'):
                rig.tmux('bind-key', '-n', key, 'detach-client')
            rig.start()
            rig.see('upgrade fixture')
            keys = {line.split(None, 4)[3] for line in rig.tmux('list-keys', '-T', 'root').splitlines()}
            self.assertTrue(keys.isdisjoint({'M-q', 'M-r', 'M-s', 'M-o', 'M-e'}))
            windows = rig.tmux('list-windows', '-t', 'pis', '-F', '#{window_id}').splitlines()
            self.assertIn(pi_id, windows)
            self.assertNotIn(picker, windows)
            self.assertEqual(len(windows), 2)

    def test_refresh_preview_when_file_is_appended(self):
        with Rig(self.directory.name) as rig:
            path = rig.session('first preview message')
            rig.start()
            rig.see('first preview message')
            rig.append(path, 'b', 'a', 'second preview must appear without moving')
            rig.see('second preview must appear without moving')

    def test_popups_hop_artifacts_and_yazi_preserve_the_pi_pane(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            path = rig.session('homepage work')
            with path.open('a') as file:
                file.write(json.dumps({'type': 'message', 'id': 'reply', 'parentId': 'a',
                                       'message': {'role': 'assistant', 'stopReason': 'stop',
                                                   'content': '[Preview](http://localhost:5173), `/`, and `docs/missing.md`'}}) + '\n')
            yazi = rig.root / 'bin/yazi'
            yazi.write_text('#!/bin/sh\nstty -icanon -echo\npwd > "$PIS_TEST_ROOT/yazi-cwd"\nprintf "YAZI fixture %s\\n" "$(stty size)"\ndd bs=1 count=1 of="${PIS_TEST_ROOT}/yazi-key" 2>/dev/null\n')
            yazi.chmod(0o755)
            opener = rig.root / 'bin/open'
            opener.write_text('#!/bin/sh\nprintf "%s\\n" "$1" > "$PIS_TEST_ROOT/opened"\n')
            opener.chmod(0o755)
            client, fd = rig.start()
            rig.see('homepage work')
            self.assertEqual(rig.screen().splitlines()[2].index('│'), 35)
            rig.send('Enter')
            rig.see('PI fixture ready')
            pane = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            rig.tmux('set-option', '-w', '-t', pane, '@pis-file', str(path))

            popup_start = len(rig.output[fd])
            os.write(fd, b'\x0f')
            rig.wait(lambda: b'http://localhost:5173' in rig.output[fd] and b'missing.md' in rig.output[fd])
            sidebar_border = ('└' + '─' * 33 + '┘').encode()
            rig.wait(lambda: b'\x1b[32;106H' + sidebar_border in rig.output[fd][popup_start:])
            self.assertNotIn(b'File  /', rig.output[fd])
            self.assertFalse((rig.root / 'opened').exists())
            os.write(fd, b'j\r')
            rig.wait(lambda: b'File not found:' in rig.output[fd])
            self.assertFalse((rig.root / 'opened').exists())
            os.write(fd, b'k')
            redraws = rig.output[fd].count(b'PI fixture ready')
            os.write(fd, b'\r')
            rig.wait(lambda: rig.output[fd].count(b'PI fixture ready') > redraws)
            rig.wait(lambda: (rig.root / 'opened').exists())
            self.assertEqual((rig.root / 'opened').read_text().strip(), 'http://localhost:5173')

            (rig.root / 'opened').unlink()
            shown = rig.output[fd].count(b'http://localhost:5173')
            os.write(fd, b'\x0f')
            rig.wait(lambda: rig.output[fd].count(b'http://localhost:5173') > shown)
            redraws = rig.output[fd].count(b'PI fixture ready')
            # SGR mouse click at the first item in the right popup.
            os.write(fd, b'\x1b[<0;110;6M\x1b[<0;110;6m' * 2)
            rig.wait(lambda: (rig.root / 'opened').exists())
            self.assertEqual((rig.root / 'opened').read_text().strip(), 'http://localhost:5173')
            rig.wait(lambda: rig.output[fd].count(b'PI fixture ready') > redraws)

            for key in (b'q', b'\x1b'):
                start = len(rig.output[fd])
                os.write(fd, b'\x05')
                rig.wait(lambda: b'YAZI fixture 29 124' in rig.output[fd][start:])
                self.assertEqual(pathlib.Path((rig.root / 'yazi-cwd').read_text().strip()).resolve(),
                                 (rig.root / 'a').resolve())
                start = len(rig.output[fd])
                os.write(fd, key)
                rig.wait(lambda: b'PI fixture ready' in rig.output[fd][start:])
                self.assertEqual((rig.root / 'yazi-key').read_bytes(), key)

            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: b'j/k gg ^U/D Enter' in rig.output[fd][start:] and
                     sidebar_border in rig.output[fd][start:])
            self.assertIn(b'Running', rig.output[fd][start:])
            os.write(fd, b'\x11')
            rig.see('homepage work')
            self.assertIsNone(client.poll())
            self.assertEqual(rig.tmux('display-message', '-p', '-t', pane, '#{pane_id}', check=False).strip(), '')

    @unittest.skipUnless(shutil.which('nvim') and shutil.which('yazi'), 'requires Neovim and Yazi')
    def test_real_yazi_reads_theme_and_keymap_and_quits_without_probe_timeout(self):
        with Rig(self.directory.name) as rig:
            config = rig.root / 'yazi-config'
            config.mkdir()
            (config / 'theme.toml').write_text('[mgr]\ncwd = { fg = "#12a4ec" }\n')
            (config / 'keymap.toml').write_text('[[mgr.prepend_keymap]]\non = "<Esc>"\nrun = "quit"\n')
            (rig.root / 'a/YAZI_THEME_FIXTURE').touch()
            rig.env.update(YAZI_CONFIG_HOME=str(config), XDG_CACHE_HOME=str(rig.root / 'cache'),
                           XDG_STATE_HOME=str(rig.root / 'state'))
            _, fd = rig.start()
            rig.see('No saved sessions.')
            for key in (b'q', b'\x1b'):
                start = len(rig.output[fd])
                os.write(fd, b'\x05')
                rig.wait(lambda: b'YAZI_THEME_FIXTURE' in rig.output[fd][start:] and
                         b'38;2;18;164;236' in rig.output[fd][start:])
                start = len(rig.output[fd])
                os.write(fd, key)
                rig.wait(lambda: b'Pi sessions' in rig.output[fd][start:], timeout=2)

    def test_hop_scrolls_continuously_and_selects_with_enter(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            first = rig.session('Session row 00')
            now = time.time()
            for i in range(1, 24):
                path = first.with_name(f'{i:02d}.jsonl')
                path.write_text(json.dumps({'type': 'session', 'cwd': str(rig.root / 'a')}) + '\n')
                rig.append(path, 'a', None, f'Session row {i:02d}')
                os.utime(path, (now - i, now - i))
            _, fd = rig.start()
            rig.see('Session row 00')
            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: b'j/k gg ^U/D Enter' in rig.output[fd][start:])
            self.assertNotIn(b'Session row 15', rig.output[fd][start:])
            os.write(fd, b'\x04\x04\x04\r')
            rig.see('PI fixture ready')
            self.assertIn(str(first.with_name('15.jsonl')),
                          (rig.root / 'pi-args').read_text().splitlines())
            os.write(fd, b'\x11')
            rig.see('Session row 00')
            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: b'j/k gg ^U/D Enter' in rig.output[fd][start:])
            os.write(fd, b'\x04\x04\x04gg\x04\x15jjk\r')
            rig.see('PI fixture ready')
            self.assertIn(str(first.with_name('01.jsonl')),
                          (rig.root / 'pi-args').read_text().splitlines())

    def test_hop_loads_archive_and_switches_back_without_restarting(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            recent = rig.session('recent homepage')
            old = recent.with_name('old.jsonl')
            old.write_text(json.dumps({'type': 'session', 'cwd': str(rig.root / 'b')}) + '\n')
            rig.append(old, 'old', None, 'archived documentation')
            age = time.time() - 4 * 86400
            os.utime(old, (age, age))
            _, fd = rig.start()
            rig.see('recent homepage')
            rig.see('Load more')
            rig.send('Enter')
            rig.see('PI fixture ready')
            first = rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()
            rig.tmux('set-option', '-w', '-t', first, '@pis-file', str(recent))

            os.write(fd, b'\x13')
            rig.wait(lambda: b'j/k gg ^U/D Enter' in rig.output[fd])
            self.assertNotIn(b'archived documentation', rig.output[fd])
            os.write(fd, b'j\r')
            rig.wait(lambda: b'Older than 72h' in rig.output[fd])
            os.write(fd, b'\r')
            second = rig.wait(lambda: (found := rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()) != first and found)
            rig.tmux('set-option', '-w', '-t', second, '@pis-file', str(old))

            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: b'j/k gg ^U/D Enter' in rig.output[fd][start:])
            os.write(fd, b'j\r')
            rig.wait(lambda: rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip() == first)
            self.assertEqual(len(rig.tmux('list-windows', '-t', 'pis').splitlines()), 3)
            os.write(fd, b'\x11')
            rig.see('recent homepage')
            self.assertEqual(rig.tmux('list-windows', '-t', 'pis', '-F', '#{window_id}').splitlines()[1:], [second])

    def test_empty_running_session_is_a_two_line_row_and_ctrl_q_closes_only_pi(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            client, fd = rig.start('b')
            rig.see('No saved sessions.')
            rig.send('a', 'Enter', 'Enter')
            rig.see('PI fixture ready')
            pane = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            keys = {line.split(None, 4)[3]: line for line in rig.tmux('list-keys', '-T', 'root').splitlines()}
            self.assertIn('kill-window', keys['C-q'])
            for key in ('M-q', 'M-r', 'M-s', 'M-o', 'M-e'):
                self.assertNotIn(key, keys)
            os.write(fd, b'\x0c')
            rig.see('No session file yet.')
            rows = rig.screen().splitlines()
            title = next(i for i, row in enumerate(rows) if 'New session' in row)
            self.assertIn('• b', rows[title + 1].split('│')[0])
            missing = rig.root / 'sessions/session.jsonl'
            rig.tmux('set-option', '-w', '-t', pane, '@pis-file', str(missing))
            rig.see('Session file not found.')
            rig.session('Session file arrived')
            rig.see('Session file arrived')
            rig.send('Enter')
            rig.see('PI fixture ready')
            os.write(fd, b'\x11')
            rig.see('Session file arrived')
            self.assertIsNone(client.poll())
            self.assertEqual(rig.tmux('list-windows', '-t', 'pis', '-F', '#{window_name}').splitlines(), ['sessions'])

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
