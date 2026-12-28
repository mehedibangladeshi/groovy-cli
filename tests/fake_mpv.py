import json
import os
import select
import signal
import socket
import sys
import subprocess
import time
from pathlib import Path

if sys.argv[1:] == ['--version']:
    print('mpv fixture')
    sys.exit(0)

# Keep the fake alive when the controlling terminal hangs up; the CLI owns cleanup.
signal.signal(signal.SIGHUP, signal.SIG_IGN)
info = os.fstat(0)
Path('stdin').write_text(json.dumps([info.st_dev, info.st_ino, sys.stdin.seekable()]))
Path('pid').write_text(str(os.getpid()))
Path('args').write_text(json.dumps(sys.argv[1:]))
endpoint = next(a.split('=', 1)[1] for a in sys.argv if a.startswith('--input-ipc-server='))
if '--ytdl=yes' in sys.argv:
    # Mirror real mpv: a link extractor runs as a child inside mpv's process group.
    prefix = '--script-opts-append=ytdl_hook-ytdl_path='
    path = next(a[len(prefix):] for a in sys.argv if a.startswith(prefix))
    extractor = subprocess.Popen(
        [path], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL)
    Path('extractor.tmp').write_text(str(extractor.pid))
    Path('extractor.tmp').replace('extractor.pid')
if Path('startup-error').exists():
    print(Path('startup-error').read_text(), flush=True)
    sys.exit(3)
if Path('exit-before-ipc').exists():
    deadline = time.monotonic() + 3
    while not Path('exit-first').exists() and time.monotonic() < deadline:
        time.sleep(0.02)
    sys.exit(0)
server = socket.socket(socket.AF_UNIX)
server.settimeout(8)
server.bind(endpoint)
server.listen()
client, _ = server.accept()
client.settimeout(8)
observed = set()
paused = False
queue = []
ids = []  # Each entry's load number, as mpv's playlist entry id.
position = None


def emit(**event):
    client.sendall((json.dumps(event, separators=(',', ':')) + '\n').encode())


def change(name, data):
    if name in observed:
        emit(event='property-change', name=name, data=data)


def log_messages():
    """The `messages` file: [level, prefix, text] triples, as log-message events."""
    if Path('messages').exists():
        for level, prefix, text in json.loads(Path('messages').read_text()):
            emit(event='log-message', level=level, prefix=prefix, text=text + '\n')


def play(index, reason='stop'):
    global position
    if position is not None:
        emit(event='end-file', reason=reason)
    position = index
    if position is None:
        change('playlist-pos', -1)
        return
    source = queue[index]
    if source.startswith('fd://'):
        fd = int(source.removeprefix('fd://'))
        current = os.fstat(fd)
        assert os.lseek(fd, 0, os.SEEK_CUR) == 0
        played = [current.st_dev, current.st_ino]
    else:
        assert source.startswith(('http://', 'https://')), source
        played = source
    with open('plays', 'a') as log:
        print(json.dumps(played), file=log)
    emit(event='start-file')
    change('playlist-pos', position)
    if Path('fail').exists():
        fail = json.loads(Path('fail').read_text())
        if fail.get('index', index) == index:
            emit(event='end-file', reason='error', file_error=fail['file_error'])
            # Like mpv: messages arrive after the events they explain.
            log_messages()
            position = None
            if index + 1 < len(queue):
                play(index + 1)
            return
    log_messages()
    if Path('hold-load').exists():
        change('seekable', True)
        return
    emit(event='file-loaded')
    change('paused-for-cache', Path('buffer-hold').exists())
    change('seekable', not Path('unseekable').exists())
    change('duration', float(Path('duration').read_text()) if Path('duration').exists() else 91.2)
    change('time-pos', 1.2)
    change('time-pos', 2.1)
    if Path('playlist-title').exists():
        change('metadata/by-key/ytdl_playlist_title', Path('playlist-title').read_text())
    if Path('untitled').exists():
        return
    if len(queue) == 1:
        change('metadata/by-key/title', 'Demo\x1b[2J')
    elif not source.startswith('fd://'):
        if not Path('media-only').exists():
            change('metadata/by-key/title', f'Link item {index + 1}')
        change('media-title', f'Media item {index + 1}')


def requests():
    global position
    pending = b''
    eof = Path('eof')
    resume = Path('resume-expansion')
    gap = None
    while True:
        if Path('exit-first').exists():
            Path('exiting').touch()
            return
        if Path('disconnect').exists():
            Path('disconnecting').touch()
            client.close()
            server.close()
            # Outlive the harness's exit deadline without leaving an unbounded process.
            time.sleep(8)
            return
        if resume.exists():
            resume.unlink()
            play(0)
        # Simulates playback reaching a time.
        if Path('advance').exists():
            change('time-pos', float(Path('advance').read_text()))
            Path('advance').unlink()
        # The fixture simulates the decoder reaching EOF, not a CLI request.
        if position is not None and eof.exists():
            eof.unlink()
            following = position + 1 if position + 1 < len(queue) else None
            if following is not None and Path('eof-gap').exists():
                # Between queue items: end-file eof, next item not started yet.
                emit(event='end-file', reason='eof')
                position = None
                gap = following
            else:
                play(following, reason='eof')
        if gap is not None and Path('gap-release').exists():
            Path('gap-release').unlink()
            play(gap)
            gap = None
        if not select.select([client], [], [], 0.05)[0]:
            continue
        chunk = client.recv(8192)
        if not chunk:
            if Path('linger-on-eof').exists():
                time.sleep(8)
            return
        pending += chunk
        while b'\n' in pending:
            line, pending = pending.split(b'\n', 1)
            yield line


for line in requests():
    request = json.loads(line)
    cmd = request['command']
    with open('commands', 'a') as log:
        print(json.dumps(cmd), file=log)
    if cmd[0] == 'observe_property':
        observed.add(cmd[2])
    elif cmd == ['get_property', 'playlist']:
        emit(request_id=request['request_id'], error='success', data=[{'id': i} for i in ids])
    elif cmd in (['get_property', 'mpv-version'], ['get_property', 'current-ao']):
        data = 'mpv fixture' if cmd[1] == 'mpv-version' else 'fixture-audio'
        emit(request_id=request['request_id'], error='success', data=data)
    elif cmd[0] in ('playlist-shuffle', 'playlist-unshuffle'):
        current = ids[position]
        entries = sorted(zip(ids, queue), reverse=cmd[0] == 'playlist-shuffle')
        ids[:], queue[:] = map(list, zip(*entries))
        position = ids.index(current)
        change('playlist-pos', position)
    elif cmd[0] == 'seek' and cmd[2] == 'absolute':
        change('time-pos', cmd[1])
    elif cmd[0] == 'get_property':
        index = int(cmd[1].split('/')[1])
        if queue[index].startswith('fd://'):
            # Like mpv: a local entry has no title to give.
            emit(request_id=request['request_id'], error='property unavailable')
            continue
        title = f'Queued {index + 1}'
        if Path('long-titles').exists():
            title += ' কবিতা তুমি স্বপ্নচারিনী হয়ে' * 4
        emit(request_id=request['request_id'], error='success', data=title)
    elif cmd[0] == 'loadfile':
        if Path('reject').exists():
            emit(request_id=request.get('request_id'), error='command failed')
            continue
        emit(request_id=request.get('request_id'), error='success')
        if Path('oversize').exists():
            client.sendall(b' ' * 65537)
            continue
        if Path('stall').exists():
            continue
        if cmd[2] == 'append':
            queue.append(cmd[1])
            ids.append(len(queue))
            change('playlist-count', len(queue))
        else:
            assert cmd[2] == 'replace'
            if Path('list-12').exists():
                # A video+list link: mpv expands the list and starts at the linked video.
                queue[:] = [f'{cmd[1]}&item={i}' for i in range(1, 13)]
                change('playlist-count', len(queue))
                play(2)
            elif Path('expand-playlist').exists():
                emit(event='start-file')
                emit(event='end-file', reason='redirect')
                queue[:] = [f'{cmd[1]}&item={i}' for i in (1, 2)]
                change('playlist-count', len(queue))
                change('playlist-pos', 0)
            else:
                queue[:] = [cmd[1]]
                change('playlist-count', len(queue))
                play(0)
    elif cmd[0] == 'playlist-play-index':
        emit(request_id=request.get('request_id'), error='success')
        play(cmd[1])
    elif cmd[0] == 'playlist-next' and position is not None and position + 1 < len(queue):
        play(position + 1)
    elif cmd[0] == 'playlist-prev' and position is not None and position > 0:
        play(position - 1)
    elif cmd == ['cycle', 'pause']:
        paused = not paused
        change('pause', paused)
    elif cmd == ['seek', 5, 'relative']:
        change('time-pos', 7.1)
    elif cmd == ['seek', -5, 'relative']:
        change('time-pos', 2.1)
