#!/usr/bin/env python3
"""Measure the real picker with synthetic inputs: python3 tests/measure_picker.py PATH_TO_PIS."""
import json
import os
import statistics
import subprocess
import tempfile
import time

from pty_regression import Rig, SWITCHER_READY


def measure():
    with tempfile.TemporaryDirectory(prefix='pis-perf-', dir='/tmp') as directory, Rig(directory) as rig:
        (rig.root / 'ready').touch()
        old = time.time() - 7 * 86400
        archive = rig.root / 'sessions/archive'
        archive.mkdir()
        for i in range(30000):
            path = archive / f'{i}.jsonl'
            path.write_text('{"type":"session","cwd":"/tmp"}\n')
            os.utime(path, (old, old))
        session = rig.session('archive benchmark fixture')
        _, fd = rig.start()
        rig.see('archive benchmark fixture', 15)
        timings = []
        switcher_times = []
        parent = 'a'
        for i in range(5):
            rig.send('Enter')
            rig.see('PI fixture ready')
            output_start = len(rig.output[fd])
            start = time.monotonic()
            os.write(fd, b'\x13')
            rig.wait(lambda: SWITCHER_READY.search(rig.output[fd], output_start))
            switcher_times.append(round((time.monotonic() - start) * 1000))
            redraws = rig.output[fd].count(b'PI fixture ready')
            os.write(fd, b'\x1b')
            rig.wait(lambda: rig.output[fd].count(b'PI fixture ready') > redraws)
            message = f'updated preview after return {i}'
            rig.append(session, str(i), parent, message)
            parent = str(i)
            start = time.monotonic()
            os.write(fd, b'\x0c')
            rig.see(message, 15)
            timings.append(round((time.monotonic() - start) * 1000))
        print(f'archive: 30,000 files, switcher ms={switcher_times}, median={statistics.median(switcher_times)}', flush=True)
        print(f'archive: return ms={timings}, median={statistics.median(timings)}', flush=True)

    with tempfile.TemporaryDirectory(prefix='pis-perf-', dir='/tmp') as directory, Rig(directory) as rig:
        session = rig.session('long benchmark fixture')
        with session.open('a') as file:
            parent = 'a'
            for i in range(18000):
                entry = str(i)
                body = ('body ' * 1598 + 'z') if i < 17999 else 'end of the synthetic long preview'
                file.write(json.dumps({'type': 'message', 'id': entry, 'parentId': parent,
                                       'message': {'role': 'user', 'content': body}}) + '\n')
                parent = entry
        start = time.monotonic()
        rig.start()
        pid = rig.tmux('display-message', '-p', '-t', 'pis:', '#{pane_pid}').strip()
        peak = 0

        # This text appears only after the preview is rendered, not in the list title.
        def preview_loaded():
            nonlocal peak
            rss = subprocess.check_output(['ps', '-o', 'rss=', '-p', pid], text=True)
            peak = max(peak, int(rss.strip()))
            return 'body body body' in rig.screen()

        rig.wait(preview_loaded, 20)
        print(f'preview: {session.stat().st_size / 1048576:.1f} MiB log, '
              f'visible in {(time.monotonic()-start)*1000:.0f} ms, sampled peak RSS {peak / 1024:.1f} MiB', flush=True)


if __name__ == '__main__':
    measure()
