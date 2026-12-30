#!/usr/bin/env python3
"""Exercise pis against isolated tmux servers and a deterministic Pi stand-in."""
import errno
import fcntl
import hashlib
import http.client
import json
import os
import pathlib
import pty
import re
import select
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest
from urllib.parse import urlsplit

BINARY = os.path.abspath(sys.argv.pop(1))
SWITCHER_READY = re.compile(rb'Enter(?: |\x1b\[C|\x1b\[[0-9;]*m|\x1b\(B)+Switch')
ARTIFACT_BORDER = re.compile(rb'\x1b\[(?:11|12);(?:41|42)H' + ('┌' + '─' * 56 + '┐').encode())
ARTIFACT_BOTTOM = re.compile(rb'\x1b\[(?:23|24);(?:41|42)H' + ('└' + '─' * 56 + '┘').encode())


class Rig:
    def __init__(self, directory):
        self.root = pathlib.Path(directory)
        for name in ('sessions', 'bin', 'a', 'b', 'b/sub'):
            (self.root / name).mkdir()
        stub = self.root / 'bin/pi'
        stub.write_text('''#!/bin/sh
case " $* " in
  *' --list-models '*) exit 0;;
  *' --mode rpc '*) exec "$PIS_TEST_ROOT/bin/rename-fixture" "$@";;
esac
printf '%s\\n' "$@" > "$PIS_TEST_ROOT/pi-args"
printf '%s\\n' "$PIS_EXECUTABLE" > "$PIS_TEST_ROOT/pis-executable"
if [ -f "$PIS_TEST_ROOT/ready" ]; then printf 'PI fixture ready\\n'; fi
exec sleep 60
''')
        stub.chmod(0o755)
        rename = self.root / 'bin/rename-fixture'
        rename.write_text(f'#!{sys.executable}\n' + '''import json, sys
request = json.loads(sys.stdin.readline())
name = request['name']
with open(sys.argv[-1], 'a') as file:
    file.write(json.dumps(dict(type='session_info', id='name', parentId='a', name=name)) + '\\n')
print(json.dumps(dict(id=request['id'], type='response', success=True)), flush=True)
''')
        rename.chmod(0o755)
        trash = self.root / 'bin/trash'
        trash.write_text('''#!/bin/sh
for path do mv "$path" "$PIS_TEST_ROOT/trashed.jsonl" || exit 1; done
''')
        trash.chmod(0o755)
        self.env = {k: v for k, v in os.environ.items() if k not in ('TMUX', 'TMUX_PANE') and (not k.startswith('PIS_') or k == 'PIS_SCREENSHOTS')}
        self.env.update(TERM='xterm-256color', TMUX_TMPDIR=directory, PIS_TEST_ROOT=directory,
                        XDG_STATE_HOME=str(self.root / 'state'), PATH=f'{self.root}/bin:{os.environ["PATH"]}')
        self.web_ca = self.root / 'state/pis/web/pis-local-ca.cer'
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

    def start(self, cwd='a', extra=()):
        attached = len(self.tmux('list-clients', check=False).splitlines())
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 35, 140, 0, 0))
        proc = subprocess.Popen([BINARY, '--session-dir', str(self.root / 'sessions'), *extra],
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

    def pairing(self):
        pattern = r'Address: (https://127\.0\.0\.1:\d+)[\s\S]*?Pairing code: (\d{6})[\s\S]*?([0-9a-f]{32})[^\n]*\n[^0-9a-f\n]*([0-9a-f]{32})'
        return self.wait(lambda: re.search(pattern, self.screen())).groups()

    def fake_branch(self, name='feature-test'):
        git = self.root / 'a/.git'
        git.mkdir(exist_ok=True)
        (git / 'HEAD').write_text(f'ref: refs/heads/{name}\n')

    def session(self, text, filename='session.jsonl', cwd='a'):
        path = self.root / 'sessions' / filename
        path.write_text(json.dumps({'type': 'session', 'cwd': str(self.root / cwd)}) + '\n')
        self.append(path, 'a', None, text)
        return path

    def append(self, path, entry, parent, text):
        with path.open('a') as file:
            file.write(json.dumps({'type': 'message', 'id': entry, 'parentId': parent,
                                   'message': {'role': 'user', 'content': text}}) + '\n')


    def reply(self, path, pane, entry, parent, text):
        with path.open('a') as file:
            file.write(json.dumps({'type': 'message', 'id': entry, 'parentId': parent,
                                   'message': {'role': 'assistant', 'stopReason': 'stop', 'content': text}}) + '\n')
        self.record_artifacts(pane)

    def record_artifacts(self, pane):
        subprocess.run([BINARY, '--pis-record-artifacts'], cwd=self.root / 'a',
                       env={**self.env, 'TMUX_PANE': pane}, check=True)


class Regression(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix='pis-test-', dir='/tmp')
        self.addCleanup(self.directory.cleanup)

    def test_web_roundtrip_through_the_same_pi_window(self):
        chrome = os.environ.get('CHROME_BIN', '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome')
        if not pathlib.Path(chrome).is_file():
            self.skipTest('Set CHROME_BIN to run the browser roundtrip')
        with Rig(self.directory.name) as rig:
            rig.fake_branch()
            fixtures = pathlib.Path(__file__).resolve().parent
            stub = rig.root / 'bin/pi'
            stub.write_bytes((fixtures / 'web-pi-fixture.mjs').read_bytes())
            (stub.parent / 'web-choice-fixture.mjs').write_bytes((fixtures / 'web-choice-fixture.mjs').read_bytes())
            path = rig.session('bridge-roundtrip')
            proc, _ = rig.start(extra=('--web', '0'))
            self.assertIsNone(proc.poll())
            url = subprocess.check_output([BINARY, '--web-url'], env=rig.env, text=True).strip()
            self.assertTrue(url.startswith('http://127.0.0.1:'))
            rig.see('bridge-roundtrip')
            rig.send('Enter')
            rig.see('PI web fixture ready')
            window = rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()
            rig.send('from-terminal', 'Enter')
            rig.see('Pi fixture reply: from-terminal')
            result = subprocess.run(['node', str(fixtures / 'web-roundtrip.mjs'), url, chrome],
                                    env=rig.env, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            rig.see('Pi fixture reply: from-chrome')
            self.assertEqual(rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip(), window)
            records = [json.loads(line).get('message', {}) for line in path.read_text().splitlines()]
            self.assertEqual([m.get('content') for m in records if m.get('role') == 'user'],
                             ['bridge-roundtrip', 'from-terminal', 'from-chrome'])

    def test_web_hotkey_pairs_to_a_window_opened_before_the_server(self):
        chrome = os.environ.get('CHROME_BIN', '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome')
        if not pathlib.Path(chrome).is_file():
            self.skipTest('Set CHROME_BIN to run the browser roundtrip')
        with Rig(self.directory.name) as rig:
            rig.fake_branch()
            fixtures = pathlib.Path(__file__).resolve().parent
            (rig.root / 'bin/pi').write_bytes((fixtures / 'web-pi-fixture.mjs').read_bytes())
            (rig.root / 'bin/web-choice-fixture.mjs').write_bytes((fixtures / 'web-choice-fixture.mjs').read_bytes())
            rig.env['PIS_WEB_BIND'] = '127.0.0.1'
            rig.env['PIS_TEST_IMAGE'] = str(fixtures.parent / 'src/web/avatars/pi.jpg')
            typed_directory = rig.root / 'typed #{session_name} 工作目录'
            typed_directory.mkdir()
            rig.env['PIS_TEST_TYPED_DIRECTORY'] = str(typed_directory.resolve())
            rig.env.pop('PIS_WEB_PORT', None)
            listener = socket.socket()
            self.addCleanup(listener.close)
            try:
                listener.bind(('127.0.0.1', 8765))
                listener.listen()
            except OSError as error:
                if error.errno != errno.EADDRINUSE:
                    raise
            archive = rig.session('history-only', 'archive.jsonl')
            path = rig.session('bridge-roundtrip')
            proc, _ = rig.start()
            self.assertIsNone(proc.poll())
            rig.see('bridge-roundtrip')
            rig.send('Enter')
            rig.see('PI web fixture ready')
            window = rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()
            rig.send('from-terminal', 'Enter')
            rig.see('Pi fixture reply: from-terminal')
            rig.tmux('select-window', '-t', 'pis:sessions')
            rig.see('Running')
            rig.send('C-k')
            url, code, left, right = rig.pairing()
            self.assertNotEqual(url, 'https://127.0.0.1:8765')
            result = subprocess.run(['node', str(fixtures / 'web-roundtrip.mjs'), url, chrome, code,
                                     left + right, str(rig.web_ca)],
                                    env=rig.env, capture_output=True, text=True, timeout=90)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            records = [json.loads(line).get('message', {}) for line in path.read_text().splitlines()]
            prompts = [m.get('content') for m in records if m.get('role') == 'user']
            self.assertEqual([p if isinstance(p, str) else None for p in prompts],
                             ['bridge-roundtrip', 'from-terminal', 'from-chrome', 'interrupt-this-round',
                              None, 'next-in-queue', 'abort-web-round', 'queued-after-stop',
                              'choice-2', 'choice-3', 'choice-5', 'terminal-only'])
            self.assertEqual([p['mimeType'] for p in prompts[4] if p['type'] == 'image'],
                             ['image/jpeg', 'image/jpeg'])
            notes = [p['text'] for p in prompts[4] if p['type'] == 'text']
            self.assertEqual(len(notes), 2)
            self.assertTrue(all(note.startswith('[Image: original ') for note in notes))
            self.assertIn('Pi fixture reply: from-chrome', rig.tmux('capture-pane', '-p', '-t', window))
            self.assertEqual(rig.tmux('list-windows', '-t', 'pis', '-F', '#{@pis-managed}').splitlines().count('1'), 2)
            launches = (rig.root / 'web-launches').read_text().splitlines()
            self.assertEqual(len(launches), 3)
            self.assertEqual([pathlib.Path(p).resolve() for p in launches[:2]], [path.resolve(), archive.resolve()])
            self.assertEqual([json.loads(line).get('message', {}).get('content') for line in archive.read_text().splitlines()
                              if json.loads(line).get('message', {}).get('role') == 'user'], ['history-only', 'resume-once'])
            self.assertIn('keep-this-reply', (rig.root / 'trashed.jsonl').read_text())
            rig.send('s')
            rig.see('Web service stopped')
            self.assertIn('Pi fixture reply: from-chrome', rig.tmux('capture-pane', '-p', '-t', window))

    def test_web_keeps_the_trusted_root_across_manager_restart(self):
        def peer(url, context, hostname=None):
            address = urlsplit(url)
            with socket.create_connection((address.hostname, address.port), timeout=3) as connection:
                with context.wrap_socket(connection, server_hostname=hostname or address.hostname) as tls:
                    return tls.getpeercert(binary_form=True)

        with Rig(self.directory.name) as rig:
            rig.session('tls restart check')
            rig.env.update(PIS_WEB_BIND='127.0.0.1', PIS_WEB_PORT='0')
            rig.start()
            rig.see('tls restart check')
            rig.send('C-k')
            url, _, left, right = rig.pairing()
            ca = rig.web_ca.read_bytes()
            self.assertEqual(left + right, hashlib.sha256(ca).hexdigest())
            self.assertEqual(rig.web_ca.parent.stat().st_mode & 0o077, 0)
            self.assertEqual(rig.web_ca.with_name('authority.pem').stat().st_mode & 0o077, 0)
            context = ssl.create_default_context(cadata=ssl.DER_cert_to_PEM_cert(ca))
            first = peer(url, context)
            with self.assertRaises(ssl.SSLCertVerificationError):
                peer(url, context, '127.0.0.2')
            with self.assertRaises(ssl.SSLCertVerificationError):
                peer(url, ssl.create_default_context())

            rig.tmux('respawn-pane', '-k', '-t', 'pis:sessions')
            rig.see('tls restart check')
            rig.send('C-k')
            url, _, left, right = rig.pairing()
            self.assertEqual(left + right, hashlib.sha256(ca).hexdigest())
            self.assertEqual(rig.web_ca.read_bytes(), ca)
            self.assertNotEqual(peer(url, context), first)

    def test_web_delete_cannot_race_terminal_resume(self):
        with Rig(self.directory.name) as rig:
            path = rig.session('resume race')
            rig.env.update(PIS_WEB_BIND='127.0.0.1', PIS_WEB_PORT='0')
            rig.start()
            rig.see('resume race')
            rig.send('C-k')
            url, code, left, right = rig.pairing()
            address = urlsplit(url)
            cookie = ''

            def request(route, data=None):
                conn = http.client.HTTPSConnection(address.hostname, address.port, timeout=5,
                                                    context=ssl._create_unverified_context())
                try:
                    conn.connect()
                    self.assertEqual(hashlib.sha256(conn.sock.getpeercert(binary_form=True)).hexdigest(), left + right)
                    conn.request('GET' if data is None else 'POST', route,
                                 None if data is None else json.dumps(data),
                                 {'Origin': url, 'Cookie': cookie, 'Content-Type': 'application/json'})
                    response = conn.getresponse()
                    return response.status, response.getheader('Set-Cookie'), response.read()
                finally:
                    conn.close()

            status, cookie, _ = request('/api/pair', {'code': code})
            self.assertEqual(status, 204)
            cookie = cookie.split(';')[0]
            status, _, body = request('/api/workbench')
            self.assertEqual(status, 200)
            route = '/api/history/' + json.loads(body)['history'][0]['id']
            rig.send('Escape')
            rig.wait(lambda: 'Phone pairing' not in rig.screen())
            rig.send('Enter')
            rig.see('Opening session')
            rig.wait(lambda: str(path) in rig.tmux('list-windows', '-t', 'pis', '-F', '#{@pis-file}'))
            self.assertEqual(request(route, {'action': 'delete'})[0], 409)
            self.assertTrue(path.exists())
            rig.send('Escape')
            rig.see('Cancelled')
            self.assertEqual(request(route, {'action': 'delete'})[0], 204)
            self.assertFalse(path.exists())
            self.assertTrue((rig.root / 'trashed.jsonl').exists())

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

    def test_popups_hop_and_artifacts_preserve_the_pi_pane(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            path = rig.session('homepage work')
            with path.open('a') as file:
                file.write(json.dumps({'type': 'message', 'id': 'reply', 'parentId': 'a',
                                       'message': {'role': 'assistant', 'stopReason': 'stop',
                                                   'content': '[Preview](http://localhost:5173), `/`, and `docs/missing.md`'}}) + '\n')
            opener = rig.root / 'bin/open'
            opener.write_text('#!/bin/sh\nprintf "%s\\n" "$1" > "$PIS_TEST_ROOT/opened"\n')
            opener.chmod(0o755)
            client, fd = rig.start()
            rig.see('homepage work')
            self.assertEqual(rig.screen().splitlines()[2].index('│'), 56)
            rig.send('Enter')
            rig.see('PI fixture ready')
            pane = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            rig.tmux('set-option', '-w', '-t', pane, '@pis-file', str(path))
            rig.record_artifacts(pane)

            popup_start = len(rig.output[fd])
            os.write(fd, b'\x0f')
            rig.wait(lambda: b'http://localhost:5173' in rig.output[fd][popup_start:]
                     and b'./docs/missing.md' in rig.output[fd][popup_start:])
            rig.wait(lambda: ARTIFACT_BORDER.search(rig.output[fd], popup_start))
            rig.wait(lambda: ARTIFACT_BOTTOM.search(rig.output[fd], popup_start))
            self.assertEqual(rig.tmux('display-message', '-p', '-t', pane, '#{pane_width}x#{pane_height}').strip(), '140x35')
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
            # SGR mouse click at the first row in the centered popup.
            os.write(fd, b'\x1b[<0;56;15M\x1b[<0;56;15m' * 2)
            rig.wait(lambda: (rig.root / 'opened').exists())
            self.assertEqual((rig.root / 'opened').read_text().strip(), 'http://localhost:5173')
            rig.wait(lambda: rig.output[fd].count(b'PI fixture ready') > redraws)

            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], start))
            self.assertIn('├'.encode(), rig.output[fd][start:])
            self.assertIn(b'Search by title', rig.output[fd][start:])
            self.assertIn(b'Last message', rig.output[fd][start:])
            rig.wait(lambda: b'Preview,' in rig.output[fd][start:])
            self.assertNotIn(b'[Preview](', rig.output[fd][start:])
            self.assertIn('╭'.encode(), rig.output[fd][start:])
            self.assertNotIn(b'current', rig.output[fd][start:])
            os.write(fd, b'\x11')
            rig.see('homepage work')
            self.assertIsNone(client.poll())
            self.assertEqual(rig.tmux('display-message', '-p', '-t', pane, '#{pane_id}').strip(), pane)

    def test_artifacts_accumulate_only_while_running(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            path = rig.session('artifact lifecycle fixture')
            _, fd = rig.start()
            rig.see('artifact lifecycle fixture')
            rig.send('Enter')
            rig.see('PI fixture ready')
            pane = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            rig.tmux('set-option', '-w', '-t', pane, '@pis-file', str(path))
            rig.reply(path, pane, 'b', 'a', '[Original](https://example.org/first) [Kept](https://example.org/kept)')
            rig.append(path, 'c', 'b', 'continue the conversation')
            rig.reply(path, pane, 'd', 'c', '[New](https://example.org/latest) [Updated](https://example.org/first)')
            rig.append(path, 'e', 'd', 'what else?')
            rig.reply(path, pane, 'f', 'e', 'No new artifacts.')
            rig.append(path, 'g', 'f', 'one more question')
            rig.tmux('set-option', '-w', '-t', pane, '@pis-state', 'working')

            os.write(fd, b'\x0c')
            rig.see('Running')
            rig.tmux('select-window', '-t', pane)
            rig.see('PI fixture ready')
            start = len(rig.output[fd])
            os.write(fd, b'\x0f')
            latest, first, kept = (b'https://example.org/' + name for name in (b'latest', b'first', b'kept'))
            rig.wait(lambda: all(url in rig.output[fd][start:] for url in (latest, first, kept)))
            shown = rig.output[fd][start:]
            self.assertLess(shown.index(latest), shown.index(first))
            self.assertLess(shown.index(first), shown.index(kept))
            self.assertEqual(shown.count(first), 1)
            self.assertIn(b'Updated', shown)
            rig.tmux('display-popup', '-C')
            rig.tmux('kill-pane', '-t', pane)
            rig.tmux('select-window', '-t', 'pis:sessions')
            rig.wait(lambda: 'Running' not in rig.screen() and 'artifact lifecycle fixture' in rig.screen())
            rig.send('Enter')
            rig.see('PI fixture ready')
            reopened = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            rig.tmux('set-option', '-w', '-t', reopened, '@pis-file', str(path))
            start = len(rig.output[fd])
            os.write(fd, b'\x0f')
            rig.wait(lambda: b'No artifacts collected yet.' in rig.output[fd][start:])
            self.assertNotIn(first, rig.output[fd][start:])

    def test_artifacts_empty_has_no_open_action(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            rig.session('no artifacts fixture')
            _, fd = rig.start()
            rig.see('no artifacts fixture')
            rig.send('Enter')
            rig.see('PI fixture ready')
            start = len(rig.output[fd])
            os.write(fd, b'\x0f')
            rig.wait(lambda: b'No artifacts collected yet.' in rig.output[fd][start:])
            rig.wait(lambda: ARTIFACT_BORDER.search(rig.output[fd], start))
            rig.wait(lambda: ARTIFACT_BOTTOM.search(rig.output[fd], start))
            self.assertNotIn(b'Enter Open', rig.output[fd][start:])
            os.write(fd, b'\x11')
            rig.see('no artifacts fixture')
            self.assertEqual(len(rig.tmux('list-windows', '-t', 'pis').splitlines()), 2)

    def test_switcher_open_cancel_keeps_origin_and_list(self):
        directory = pathlib.Path(self.directory.name) / 'folder with spaces'
        directory.mkdir()
        with Rig(str(directory)) as rig:
            (rig.root / 'ready').touch()
            rig.session('silent history')
            _, fd = rig.start()
            rig.see('silent history')
            rig.send('a', 'Enter')
            rig.see('PI fixture ready')
            origin = rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()
            (rig.root / 'ready').unlink()
            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], start))
            os.write(fd, b'j\r')
            rig.wait(lambda: b'Opening' in rig.output[fd][start:])
            os.write(fd, b'\x1b')
            rig.wait(lambda: b'Cancelled Pi startup' in rig.output[fd][start:])
            self.assertEqual(rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip(), origin)
            self.assertEqual(len(rig.tmux('list-windows', '-t', 'pis').splitlines()), 2)

    def test_manager_still_renames_and_trashes_history_with_confirmation(self):
        with Rig(self.directory.name) as rig:
            history = rig.session('History')
            rig.start()
            rig.see('History')
            rig.send('r')
            rig.see('Rename session')
            rig.send('C-u', *'Renamed', 'Enter')
            rig.see('Renamed')
            rig.wait(lambda: '"name": "Renamed"' in history.read_text())
            rig.send('d')
            rig.see('Move session to Trash?')
            self.assertTrue(history.exists())
            rig.send('Enter')
            rig.wait(lambda: not history.exists())
            self.assertTrue((rig.root / 'trashed.jsonl').exists())

    def test_switcher_searches_titles_and_esc_restores_filtered_navigation(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            origin = rig.session('Origin', cwd='path-only-marker')
            first = rig.session('Alpha JK', 'first.jsonl')
            second = rig.session('Beta jk', 'second.jsonl')
            rig.append(origin, 'b', 'a', 'body-only-marker in the latest message')
            rig.append(first, 'b', 'a', 'first matching preview')
            rig.append(second, 'b', 'a', 'second matching preview')
            now = time.time()
            for i, path in enumerate((origin, first, second)):
                os.utime(path, (now - i, now - i))
            _, fd = rig.start()
            rig.see('Origin')
            rig.send('Enter')
            rig.see('PI fixture ready')
            pane = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            rig.tmux('set-option', '-w', '-t', pane, '@pis-file', str(origin))

            for query in (b'body-only-marker', b'path-only-marker'):
                start = len(rig.output[fd])
                os.write(fd, b'\x13')
                rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], start))
                rig.wait(lambda: b'body-only-marker' in rig.output[fd][start:])
                os.write(fd, b'ard')
                os.write(fd, b'/' + query)
                rig.wait(lambda: b'No matching titles.' in rig.output[fd][start:])
                start = len(rig.output[fd])
                os.write(fd, b'\x1b')
                rig.wait(lambda: b'\x1b[?25l' in rig.output[fd][start:])
                redraws = rig.output[fd].count(b'PI fixture ready')
                os.write(fd, b'\r')  # the filter is retained, so there is still nothing to open
                os.write(fd, b'\x1b')
                self.assertEqual(rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip(), pane)
                rig.wait(lambda: rig.output[fd].count(b'PI fixture ready') > redraws)

            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], start))
            os.write(fd, b'/jk')
            rig.wait(lambda: b'first matching preview' in rig.output[fd][start:])
            start = len(rig.output[fd])
            os.write(fd, b'\x1b')
            rig.wait(lambda: b'\x1b[?25l' in rig.output[fd][start:])
            start = len(rig.output[fd])
            os.write(fd, b'\x1b[B')  # Down
            rig.wait(lambda: b'second matching preview' in rig.output[fd][start:])
            start = len(rig.output[fd])
            os.write(fd, b'\x1b[A')  # Up
            rig.wait(lambda: b'first matching preview' in rig.output[fd][start:])
            os.write(fd, b'jkj\r')
            rig.wait(lambda: rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip() != pane)
            self.assertIn(str(second), (rig.root / 'pi-args').read_text().splitlines())
            self.assertTrue(all(path.exists() for path in (origin, first, second)))

    def test_switcher_enter_in_search_opens_the_selected_session(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            origin = rig.session('Origin')
            target = rig.session('Alpha JK', 'target.jsonl')
            rig.append(target, 'b', 'a', 'preview for direct selection')
            os.utime(origin, None)
            _, fd = rig.start()
            rig.see('Origin')
            pane = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], start))
            os.write(fd, b'/ALPHA')
            rig.wait(lambda: b'preview for direct selection' in rig.output[fd][start:])
            os.write(fd, b'\r')
            rig.wait(lambda: rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip() != pane)
            rig.see('PI fixture ready')
            self.assertIn(str(target), (rig.root / 'pi-args').read_text().splitlines())

    def test_switcher_refreshes_running_name_and_completion_state(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            rig.session('Initial')
            _, fd = rig.start()
            rig.see('Initial')
            rig.send('Enter')
            rig.see('PI fixture ready')
            pane = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            rig.tmux('set-option', '-w', '-t', pane, '@pis-state', 'working')
            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], start))
            self.assertRegex(bytes(rig.output[fd][start:]), re.compile('◝|◞|◟|◜'.encode()))
            rig.tmux('set-option', '-w', '-t', pane, '@pis-title', 'Quartz')
            rig.tmux('set-option', '-w', '-t', pane, '@pis-state', 'complete')
            rig.wait(lambda: b'Quartz' in rig.output[fd][start:] and '✓'.encode() in rig.output[fd][start:])

    def test_reattach_replaces_the_old_yazi_shortcut(self):
        with Rig(self.directory.name) as rig:
            rig.start()
            rig.see('No saved sessions.')
            def binding():
                return next(line for line in rig.tmux('list-keys', '-T', 'root').splitlines()
                            if line.split()[:4] == ['bind-key', '-T', 'root', 'C-e'])

            self.assertIn('--pis-popup workspace', binding())
            rig.tmux('bind-key', '-n', 'C-e', 'display-popup', 'yazi')
            self.assertIn('yazi', binding())
            rig.start()
            self.assertIn('--pis-popup workspace', binding())
            self.assertNotIn('yazi', binding())

    def test_workspace_navigates_and_refreshes_without_opening_files(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            project = rig.root / 'a'
            child = project / 'worktree'
            child.mkdir()
            (project / 'README.md').touch()
            (child / 'Nested.txt').touch()
            opener = rig.root / 'bin/open'
            opener.write_text('#!/bin/sh\ntouch "$PIS_TEST_ROOT/opened"\n')
            opener.chmod(0o755)
            rig.session('workspace fixture')
            _, fd = rig.start()
            rig.see('workspace fixture')
            rig.send('Enter')
            rig.see('PI fixture ready')
            pane = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            start = len(rig.output[fd])
            os.write(fd, b'\x05')
            rig.wait(lambda: b'README.md' in rig.output[fd][start:])
            draw = rig.output[fd].index(b'Workspace', start)
            right_edge = re.compile(rb'\x1b\[3;(?:35H|34H(?:\x1b\[[0-9;]*[Km])*\x1b\[C)' + '│'.encode())
            rig.wait(lambda: right_edge.search(rig.output[fd], draw))
            self.assertIn('\uf07b'.encode(), rig.output[fd][draw:])  # folder
            self.assertIn('\uf48a'.encode(), rig.output[fd][draw:])  # Markdown
            self.assertNotIn('┌'.encode(), rig.output[fd][draw:])
            self.assertNotIn('─'.encode() * 10, rig.output[fd][draw:])
            self.assertNotIn(b'Nested.txt', rig.output[fd][start:])

            start = len(rig.output[fd])
            os.write(fd, b'\r')
            rig.wait(lambda: b'Nested.txt' in rig.output[fd][start:])
            start = len(rig.output[fd])
            (child / 'Fresh.log').touch()
            rig.wait(lambda: b'Fresh.log' in rig.output[fd][start:])
            redraws = rig.output[fd].count(b'PI fixture ready')
            os.write(fd, b'\r')  # the selected file has no open action
            self.assertFalse((rig.root / 'opened').exists())
            start = len(rig.output[fd])
            os.write(fd, b'h')
            rig.wait(lambda: b'README.md' in rig.output[fd][start:])
            os.write(fd, b'\x1b')
            rig.wait(lambda: rig.output[fd].count(b'PI fixture ready') > redraws)
            self.assertFalse((rig.root / 'opened').exists())
            self.assertEqual(rig.tmux('display-message', '-p', '-t', pane, '#{pane_width}x#{pane_height}').strip(), '140x35')
            pane_cwd = rig.tmux('display-message', '-p', '-t', pane, '#{pane_current_path}').strip()
            self.assertEqual(pathlib.Path(pane_cwd).resolve(), project.resolve())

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
            rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], start))
            self.assertNotIn(b'Session row 21', rig.output[fd][start:])
            os.write(fd, b'j' * 21 + b'\r')
            rig.see('PI fixture ready')
            self.assertIn(str(first.with_name('21.jsonl')),
                          (rig.root / 'pi-args').read_text().splitlines())
            pane = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            rig.tmux('set-option', '-w', '-t', pane, '@pis-file', str(first.with_name('21.jsonl')))
            os.write(fd, b'\x11')
            rig.see('Running · 1')
            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], start))
            os.write(fd, b'jj\r')
            rig.see('PI fixture ready')
            self.assertIn(str(first.with_name('01.jsonl')),
                          (rig.root / 'pi-args').read_text().splitlines())

    def test_hop_uses_archive_loaded_in_manager_and_switches_without_restarting(self):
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

            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], start))
            self.assertNotIn(b'archived documentation', rig.output[fd])
            os.write(fd, b'\x11')
            rig.see('Load more')
            rig.send('j', 'Enter')
            rig.see('archived documentation')
            ready_seen = rig.output[fd].count(b'PI fixture ready')
            rig.send('Enter')
            rig.wait(lambda: rig.output[fd].count(b'PI fixture ready') > ready_seen)
            second = rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()
            self.assertNotEqual(second, first)
            rig.tmux('set-option', '-w', '-t', second, '@pis-file', str(old))

            start = len(rig.output[fd])
            os.write(fd, b'\x13')
            rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], start))
            os.write(fd, b'j\r')
            rig.wait(lambda: rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip() == first)
            self.assertEqual(len(rig.tmux('list-windows', '-t', 'pis').splitlines()), 3)
            os.write(fd, b'\x11')
            rig.see('recent homepage')
            self.assertEqual(rig.tmux('list-windows', '-t', 'pis', '-F', '#{window_id}').splitlines()[1:], [first, second])

    def test_empty_running_session_is_a_two_line_row_and_ctrl_q_keeps_pi(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            client, fd = rig.start('b')
            rig.see('No saved sessions.')
            rig.send('a', 'Enter')
            rig.see('PI fixture ready')
            pane = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_id}').strip()
            keys = {line.split(None, 4)[3]: line for line in rig.tmux('list-keys', '-T', 'root').splitlines()}
            self.assertIn('select-window', keys['C-q'])
            self.assertNotIn('kill-window', keys['C-q'])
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
            self.assertEqual(rig.tmux('display-message', '-p', '-t', pane, '#{pane_id}').strip(), pane)
            rig.send('d')
            rig.wait(lambda: rig.tmux('list-windows', '-t', 'pis', '-F', '#{window_name}').splitlines() == ['sessions'])
            self.assertTrue(missing.exists())

    def test_add_opens_a_fresh_window_and_keeps_the_original_running(self):
        with Rig(self.directory.name) as rig:
            (rig.root / 'ready').touch()
            project = rig.root / 'b/a project'
            project.mkdir()
            session = rig.session('original session', cwd='b/a project')
            _, fd = rig.start()
            rig.see('original session')
            rig.send('Enter')
            rig.see('PI fixture ready')
            origin = rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()
            pane = rig.tmux('display-message', '-p', '-t', origin, '#{pane_id}').strip()
            pid = rig.tmux('display-message', '-p', '-t', origin, '#{pane_pid}')
            rig.tmux('set-option', '-w', '-t', origin, '@pis-state', 'working')
            rig.tmux('set-option', '-w', '-t', origin, '@pis-file', str(session))

            executable = (rig.root / 'pis-executable').read_text().strip()
            subprocess.run([executable, '--pis-add'], cwd=project,
                           env={**rig.env, 'TMUX_PANE': pane}, check=True, timeout=15)
            fresh = rig.tmux('display-message', '-p', '-t', 'pis:', '#{window_id}').strip()
            self.assertNotEqual(fresh, origin)
            cwd = rig.tmux('display-message', '-p', '-t', fresh, '#{pane_current_path}').strip()
            self.assertEqual(pathlib.Path(cwd).resolve(), project.resolve())
            self.assertEqual(rig.tmux('display-message', '-p', '-t', origin, '#{pane_pid}'), pid)
            self.assertEqual(rig.tmux('display-message', '-p', '-t', origin, '#{@pis-state}').strip(), 'working')
            args = (rig.root / 'pi-args').read_text().splitlines()
            self.assertNotIn('--session', args)
            self.assertEqual(args[args.index('--session-dir') + 1], str(rig.root / 'sessions'))
            os.write(fd, b'\x11')
            rig.see('Running · 2')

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
            rig.send('C-u', 'b', 'a', 'd', 'Enter')
            rig.see('does not exist')
            rig.send('C-u', 's', 'u', 'b', 'Enter')
            rig.see('PI fixture ready')
            cwd = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_current_path}').strip()
            self.assertEqual(pathlib.Path(cwd).resolve(), rig.root.resolve() / 'b/sub')


if __name__ == '__main__':
    unittest.main()
