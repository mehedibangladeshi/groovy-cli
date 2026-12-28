import fcntl
import hashlib
import http.server
import io
import json
import platform
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import termios
import time
import unittest
import zipfile
from pathlib import Path

CLI = sys.argv.pop(1)
SPINNER = '⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏'
# Inert header bytes, never decoded; the PTY uses only fake mpv.
MP3_HEADER = b'ID3\x04' + bytes(8)
LINK = 'https://media.example.test/watch?v=Fixture_001'
LINK_TIMEOUT_ENV = 'GROOVY_CLI_DEBUG_LINK_TIMEOUT_MS'
GROOVY = ['▄▀▀ █▀▄ ▄▀▄ ▄▀▄ █ █ ▀▄▀', '▀▄█ █▀▄ ▀▄▀ ▀▄▀ ▀▄▀  █ ']
CLI_WORD = ['▄▀▀ █   ▀█▀', '▀▄▄ █▄▄ ▄█▄']
# One line from 60 columns, stacked below that, plain text when tiny.
LOGO = [f'{a}   {b}' for a, b in zip(GROOVY, CLI_WORD)]
STACKED = GROOVY + CLI_WORD
PLAIN = 'GROOVY CLI'
INTRO_ENV = 'GROOVY_CLI_DEBUG_INTRO'
# Text only that startup animation shows: spectrum, tuner, playhead, stereo, scope.
INTROS = {1: '▅', 2: ' FM ', 3: '╸', 4: '░', 5: '▀▀▀▀'}
STUTTER = ['▆▃▇▅▄', '▂▆▃▇▁', '▁▃▁▂▁']
# Alternate screen without autowrap and with the cursor hidden, and the way back.
ENTER = b'\x1b[?1049h\x1b[?7l\x1b[?25l'
LEAVE = b'\x1b[?2026l\x1b[?25h\x1b[?7h\x1b[?1049l'
SHOW, HIDE = b'\x1b[?25h', b'\x1b[?25l'
# A frame repaints in place inside synchronized output: home, every line ending in
# erase-to-end-of-line, then erase-below only after the last one.
BEGIN, END = b'\x1b[?2026h', b'\x1b[?2026l'
FRAME = BEGIN + HIDE + b'\x1b[H'


def claim_terminal():
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


def ignore_child_exit():
    signal.signal(signal.SIGCHLD, signal.SIG_IGN)


def fill_output(fd):
    # Fill the owned PTY/pipe without reading from the corresponding peer.
    for chunk in (b'x' * 4096, b'x'):
        for _ in range(4096):
            try:
                os.write(fd, chunk)
            except BlockingIOError:
                break
        else:
            raise AssertionError('could not fill output')


class Terminal(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.master, self.slave = pty.openpty()
        self.addCleanup(self.close_terminal)
        self.addCleanup(os.close, self.slave)
        self.before = termios.tcgetattr(self.slave)
        self.resize(200)
        self.pending = b''
        self.output = bytearray()
        # Debug-build-only overrides for the CLI's link timeout (see src/mpv.rs).
        self.extra_env = {}
        # Never read or write the real user's config.
        self.config = self.root / 'config'
        self.marker = self.config / 'groovy-cli' / 'minimal'
        self.home_env = {'HOME': str(self.root / 'home'),
                         'XDG_DATA_HOME': str(self.root / 'data'),
                         'GROOVY_CLI_SYSTEM_TOOLS': '',
                         'XDG_CONFIG_HOME': str(self.config), 'GROOVY_CLI_MINIMAL': '',
                         # No startup animation, except in its own tests.
                         INTRO_ENV: '0'}

    def resize(self, columns, rows=40):
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack('HHHH', rows, columns, 0, 0))

    def close_terminal(self):
        if self.master is not None:
            os.close(self.master)
            self.master = None

    def launch(self, controlling_terminal=False, stderr=None, *, before_exec=None, args=(), ready='q quit'):
        env = dict(os.environ, **{'PATH': str(self.root), 'NO_COLOR': '1',
                                  **self.home_env, **self.extra_env})
        self.cli = subprocess.Popen(
            [CLI, *args], cwd=self.root, env=env,
            stdin=self.slave, stdout=self.slave,
            stderr=self.slave if stderr is None else stderr,
            start_new_session=True,
            preexec_fn=claim_terminal if controlling_terminal else before_exec)
        self.addCleanup(self.stop, self.cli)
        self.expect(ready)

    def stop(self, cli):
        if cli.poll() is None:
            try:
                if self.master is not None:
                    self.send('q')
                cli.wait(timeout=1)
            except (OSError, subprocess.TimeoutExpired):
                pass
            finally:
                if cli.poll() is None:
                    os.killpg(cli.pid, signal.SIGKILL)
                    cli.wait(timeout=3)

    def read_output(self):
        chunk = os.read(self.master, 8192)
        self.output.extend(chunk)
        return chunk

    def drain_output(self):
        while select.select([self.master], [], [], 0)[0]:
            self.read_output()

    def read_for(self, seconds):
        deadline = time.monotonic() + seconds
        while (remaining := deadline - time.monotonic()) > 0:
            if select.select([self.master], [], [], remaining)[0]:
                self.read_output()

    def spinner_frames(self):
        text = self.output.decode('utf-8', 'ignore')
        return {c for c in text if c in SPINNER}

    def expect(self, text, timeout=4):
        deadline = time.monotonic() + timeout
        while text.encode() not in self.pending:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or self.cli.poll() is not None or not select.select(
                    [self.master], [], [], remaining)[0]:
                self.fail(f'missing {text!r} in {self.pending!r}')
            self.pending += self.read_output()
        self.pending = self.pending.split(text.encode(), 1)[1]

    def frames(self, data=None):
        data = bytes(self.output if data is None else data)
        return [self.content(f) for f in data.split(FRAME)[1:]]

    def content(self, frame):
        """A frame's lines, without what surrounds them."""
        text = frame.split(b'\x1b[J')[0].replace(b'\x1b[K', b'')
        return text.decode('utf-8', 'ignore')

    def shows(self, state, title='', right='', timeout=4):
        """Wait for a frame with state and right-hand text on line 1, title on line 2.

        The logo above the screen is not counted."""
        deadline = time.monotonic() + timeout
        while True:
            parts = self.pending.split(FRAME)
            for i, part in enumerate(parts):
                lines = self.content(part).split('\r\n')
                lines = self.below_logo(lines)
                if (len(lines) > 2 and state in lines[0] and right in lines[0]
                        and title in lines[1]):
                    self.pending = FRAME.join(parts[i:])
                    return
            remaining = deadline - time.monotonic()
            if remaining <= 0 or self.cli.poll() is not None or not select.select(
                    [self.master], [], [], remaining)[0]:
                self.fail(f'no frame {state!r} {title!r} {right!r} in {self.pending[-600:]!r}')
            self.pending += self.read_output()

    def below_logo(self, lines):
        for logo in (LOGO, STACKED, [PLAIN]):
            if lines[:len(logo)] == logo:
                return lines[len(logo):]
        return lines

    def send(self, keys):
        os.write(self.master, keys.encode())

    def wait_exit(self, timeout=3):
        """Wait for the CLI while reading its output, as a terminal does."""
        deadline = time.monotonic() + timeout
        while self.master is not None and self.cli.poll() is None and time.monotonic() < deadline:
            self.read_for(0.02)
        return self.cli.wait(timeout=max(0, deadline - time.monotonic()))

    def quit(self):
        self.send('q')
        self.assertEqual(self.wait_exit(), 0)
        self.assertEqual(termios.tcgetattr(self.slave), self.before)
        self.assertEqual(self.after_leave(), b'')

    def after_leave(self):
        """What was printed after the app last left the alternate screen."""
        self.drain_output()
        _, left, rest = bytes(self.output).rpartition(LEAVE)
        self.assertTrue(left, 'the alternate screen was not left')
        self.assertNotIn(b'\x1b', rest)
        return rest

    def fake(self):
        mpv = self.root / 'mpv'
        script = Path(__file__).with_name('fake_mpv.py').read_text()
        mpv.write_text(f'#!{sys.executable}\n{script}')
        mpv.chmod(0o700)
        # Links are only started when yt-dlp is installed.
        self.tool('yt-dlp', '')

    def tool(self, name, body):
        path = self.root / name
        path.write_text(f'#!{sys.executable}\n{body}')
        path.chmod(0o700)
        return str(path)

    def fake_manager(self):
        """Fake package manager (and sudo); returns the commands `y` should run."""
        self.extra_env['GROOVY_CLI_SYSTEM_TOOLS'] = '1'
        log = str(self.root / 'installs')
        record = ('import json, os, sys\n'
                  f'open({log!r}, "a").write(json.dumps(sys.argv) + "\\n")\n')
        # Reads like sudo's password prompt, then "installs" whatever is staged.
        manager = record + (
            f'os.chdir({str(self.root)!r})\n'
            'print("Password:", flush=True)\n'
            'line = sys.stdin.readline()\n'
            'open("typed", "w").write(json.dumps('
            '[line, os.get_blocking(0), os.get_blocking(1)]))\n'
            'if os.path.exists("fail"): sys.exit(1)\n'
            'if os.path.exists("staged"): os.rename("staged", "mpv")\n')
        if sys.platform == 'darwin':
            return [[self.tool('brew', manager), 'install']]
        self.tool('apt-get', 'raise SystemExit("apt-get must only be detected")')
        command = [self.tool('apt', manager), 'install']
        if os.geteuid() == 0:
            return [command]
        sudo = self.tool('sudo', record + 'os.execv(sys.argv[1], sys.argv[1:])\n')
        return [[sudo, *command], command]

    def arm(self):
        self.send('i')
        self.expect('Run it now?')
        self.read_for(0.4)  # `y` only counts once the prompt has been up a while.

    def confirm(self):
        self.arm()
        self.send('y')

    def installs(self):
        log = self.root / 'installs'
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []

    def commands(self):
        return [json.loads(line) for line in (self.root / 'commands').read_text().splitlines()]

    def wait_commands(self, matches, count=1):
        """Wait for the fake to log what was sent: it reads apart from the screen."""
        def logged():
            return sum(map(matches, self.commands()))
        deadline = time.monotonic() + 4
        while logged() < count and time.monotonic() < deadline:
            self.read_for(0.05)
        self.assertGreaterEqual(logged(), count, self.commands())

    def load(self, controlling_terminal=False, stderr=None, args=()):
        self.fake()
        (self.root / 'empty.mp3').touch()
        self.launch(controlling_terminal, stderr, args=args)
        self.send('lempty.mp3\r')

    def playing(self, controlling_terminal=False, stderr=None):
        self.load(controlling_terminal, stderr)
        self.shows('Playing', 'Demo[2J')

    def live_player(self):
        pid = int((self.root / 'pid').read_text())
        self.assertEqual(os.getpgid(pid), pid)
        self.addCleanup(self.stop_test_player, pid)
        return pid

    def stop_test_player(self, pid, group=None):
        # Failure fallback only. While the CLI is alive it still owns its
        # children and their PIDs; after it exits, PIDs may be reused.
        if self.cli.poll() is not None:
            return
        group = pid if group is None else group
        try:
            if os.getpgid(pid) == group:
                os.killpg(group, signal.SIGKILL)
        except ProcessLookupError:
            pass

    def fake_extractor(self):
        extractor = self.root / 'yt-dlp'
        extractor.write_text(f'#!{sys.executable}\nimport time\ntime.sleep(60)\n')
        extractor.chmod(0o700)

    def live_extractor(self):
        marker = self.root / 'extractor.pid'
        deadline = time.monotonic() + 3
        while not marker.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertTrue(marker.exists(), 'fake mpv did not start the extractor')
        player = self.live_player()
        extractor = int(marker.read_text())
        self.assertEqual(os.getpgid(extractor), player)
        self.addCleanup(self.stop_test_player, extractor, player)
        return player, extractor

    def assert_extractor_exited(self, pid):
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return
            # mpv's orphan is reaped asynchronously by the system.
            time.sleep(0.02)
        self.fail(f'extractor {pid} was not cleaned up')

    def assert_exited(self, pid, *, terminal_survives=True, returncode=0, stderr=True):
        code = self.wait_exit()
        if terminal_survives:
            self.assertEqual(code, returncode)
        else:
            self.assertGreaterEqual(code, 0)  # Not killed by the hangup signal.
        # A zombie still has a PID until its parent reaps it.
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)
        if terminal_survives:
            self.assertEqual(termios.tcgetattr(self.slave), self.before)
            rest = self.after_leave()
            if returncode and stderr:
                self.assertIn(b'Error: ', rest)  # Readable on the user's screen.
            else:
                self.assertEqual(rest, b'')

    def test_keyboard_interrupt(self):
        (self.root / 'linger-on-eof').touch()
        self.playing()
        pid = self.live_player()
        self.send('\x03')
        self.assert_exited(pid)

    def test_sigint(self):
        self.signalled(signal.SIGINT)

    def signalled(self, number):
        (self.root / 'linger-on-eof').touch()
        self.playing()
        pid = self.live_player()
        self.cli.send_signal(number)
        self.assert_exited(pid)

    def test_sigterm(self):
        self.signalled(signal.SIGTERM)

    def test_sighup(self):
        self.signalled(signal.SIGHUP)

    def test_panic_message_is_on_the_normal_screen(self):
        self.extra_env['GROOVY_CLI_DEBUG_PANIC'] = '1'
        self.load()
        self.assertEqual(self.wait_exit(), 101)
        pid = int((self.root / 'pid').read_text())
        self.assertIn(b'debug panic', self.after_leave())
        self.assertEqual(self.output.count(LEAVE), 1)
        self.assertEqual(termios.tcgetattr(self.slave), self.before)
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)
        log = (self.config / 'groovy-cli/log').read_text()
        self.assertRegex(log, r'panic: .*src/main\.rs:\d+:\d+: \| debug panic\n')
        self.assertIn(f'tool: mpv at {self.root}/mpv', log)

    def test_signal_before_the_first_write_does_not_leave(self):
        if sys.platform == 'linux':
            # A full queue can still find room here; suspended output takes nothing.
            termios.tcflow(self.slave, termios.TCOOFF)
            self.addCleanup(termios.tcflow, self.slave, termios.TCOON)
        else:
            flood = os.open(os.ttyname(self.slave), os.O_WRONLY | os.O_NOCTTY | os.O_NONBLOCK)
            self.addCleanup(os.close, flood)
            fill_output(flood)
        self.cli = subprocess.Popen(
            [CLI], cwd=self.root, env=dict(os.environ, **self.home_env, PATH=str(self.root)),
            stdin=self.slave, stdout=self.slave, stderr=self.slave, start_new_session=True)
        self.addCleanup(self.stop, self.cli)
        deadline = time.monotonic() + 3
        while termios.tcgetattr(self.slave) == self.before:  # Handlers are in place.
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.01)
        time.sleep(0.1)
        self.cli.send_signal(signal.SIGTERM)
        time.sleep(0.15)  # Still no room while the app is leaving.
        if sys.platform == 'linux':
            termios.tcflow(self.slave, termios.TCOON)
        self.assertEqual(self.wait_exit(), 0)
        self.drain_output()
        self.assertNotIn(b'\x1b[?1049', self.output)

    def test_runs_on_the_alternate_screen(self):
        self.launch()
        self.read_for(1)
        self.assertTrue(self.output.startswith(ENTER), self.output[:40])
        self.assertIn(FRAME, self.output)  # Drawn from the top left.
        self.assertNotIn(b'\x1b[?1049l', self.output)
        self.assertNotIn(SHOW, self.output)
        self.quit()
        self.assertEqual(self.output.count(b'\x1b[?1049h'), 1)
        self.assertEqual(self.output.count(b'\x1b[?1049l'), 1)
        self.assertTrue(self.output.endswith(LEAVE))

    def test_cursor_shows_only_on_the_input_screen(self):
        for args, row in (([], 4), (['--minimal'], 2)):
            with self.subTest(args=args):
                self.forget()
                self.launch(args=args)
                self.read_for(1)
                self.assertNotIn(SHOW, self.output)
                self.send('labé')
                self.expect('File: abé')
                self.read_for(0.3)
                # The input line is written last, so the cursor ends after the text.
                end = f'\x1b[{row};1H   File: abé'.encode() + SHOW + END
                self.assertTrue(self.output.endswith(end), self.output[-80:])
                self.send('\x1b')
                self.expect('Ready')
                self.read_for(0.3)
                self.assertGreater(self.output.rfind(HIDE), self.output.rfind(SHOW))
                self.quit()

    def test_resize_redraws_from_a_clear_screen(self):
        self.launch(args=['--minimal'])
        self.assert_silent()
        for size in ((200, 30), (60, 30)):
            self.output.clear()
            self.resize(*size)
            self.read_for(0.4)
            # Seen by polling and as an event, so possibly drawn twice.
            self.assertIn(self.output.count(FRAME), (1, 2), self.output)
            self.assert_silent()
        self.quit()

    def test_exit_sequences_wait_for_a_full_pty(self):
        self.launch()
        self.read_for(1)
        flood = os.open(os.ttyname(self.slave), os.O_WRONLY | os.O_NOCTTY | os.O_NONBLOCK)
        self.addCleanup(os.close, flood)
        fill_output(flood)
        self.send('\x03')
        time.sleep(0.15)  # Full while the app is leaving.
        self.assertEqual(self.wait_exit(), 0)
        self.drain_output()
        self.assertTrue(self.output.endswith(LEAVE), self.output[-80:])

    def assert_on_normal_screen(self, text):
        before = bytes(self.output[:self.output.rindex(text)])
        self.assertGreater(before.rfind(LEAVE), before.rfind(ENTER))

    def test_signal_during_install_does_not_return_to_the_app(self):
        self.fake_manager()
        (self.root / 'empty.mp3').touch()
        self.launch()
        self.send('lempty.mp3\r')
        self.expect('i install')
        self.confirm()
        self.expect('Password:')
        self.cli.send_signal(signal.SIGTERM)
        self.send('\r')
        self.assertEqual(self.wait_exit(), 0)
        self.assertEqual(termios.tcgetattr(self.slave), self.before)
        self.drain_output()
        self.assert_on_normal_screen(b'Password:')
        self.assertNotIn(b'\x1b', self.output[self.output.rindex(b'Password:'):])

    def test_terminal_close(self):
        (self.root / 'linger-on-eof').touch()
        self.playing(controlling_terminal=True)
        pid = self.live_player()
        self.close_terminal()
        self.assert_exited(pid, terminal_survives=False)

    def hang_up(self):
        self.close_terminal()
        self.assertGreaterEqual(self.cli.wait(timeout=2), 0)

    def test_hangup_without_sighup_while_idle(self):
        self.launch()
        self.read_for(1)  # Past the startup animation: nothing is being written.
        self.hang_up()

    def hangup_while(self, state):
        (self.root / 'linger-on-eof').touch()
        self.playing()
        pid = self.live_player()
        if state == 'Paused':
            self.send(' ')
            self.shows('Paused', 'Demo')
            self.read_for(0.3)
        self.hang_up()
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)

    def test_hangup_without_sighup_while_playing(self):
        self.hangup_while('Playing')

    def test_hangup_without_sighup_while_paused(self):
        self.hangup_while('Paused')

    def test_ipc_loss_with_mpv_alive(self):
        self.playing()
        pid = self.live_player()
        (self.root / 'disconnect').touch()
        self.assert_exited(pid, returncode=1)
        self.assertTrue((self.root / 'disconnecting').exists())

    def test_mpv_exits_first(self):
        self.playing()
        pid = self.live_player()
        (self.root / 'exit-first').touch()
        self.assert_exited(pid, returncode=1)
        self.assertTrue((self.root / 'exiting').exists())

    def test_interrupt_with_full_pty(self):
        blocking = os.get_blocking(self.slave)
        self.playing()
        pid = self.live_player()
        # An independent open lets the test fill the queue without changing
        # any status flags shared by the CLI and its inherited slave fds.
        flood = os.open(os.ttyname(self.slave), os.O_WRONLY | os.O_NOCTTY | os.O_NONBLOCK)
        self.addCleanup(os.close, flood)
        fill_output(flood)
        self.send('l\x03')  # Request a redraw, then interrupt without draining output.
        self.assertEqual(self.cli.wait(timeout=3), 0)
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)
        self.assertEqual(termios.tcgetattr(self.slave), self.before)
        self.assertEqual(os.get_blocking(self.slave), blocking)
        # Capture startup through teardown, without draining during shutdown.
        self.drain_output()
        self.assertNotIn(b'\x1b[?2004', self.output)

    def test_nonterminal_stdout_is_rejected_before_playback(self):
        self.fake()
        (self.root / 'empty.mp3').touch()
        target = self.root / 'stdout'
        with target.open('wb') as redirected:
            self.cli = subprocess.Popen(
                [CLI], cwd=self.root,
                env=dict(os.environ, **self.home_env, PATH=str(self.root)),
                stdin=self.slave, stdout=redirected, stderr=self.slave,
                start_new_session=True)
            self.addCleanup(self.stop, self.cli)
            self.send('lempty.mp3\r')
            self.assertEqual(self.cli.wait(timeout=3), 1)
        self.assertEqual(target.read_bytes(), b'')
        self.assertFalse((self.root / 'pid').exists())
        self.assertEqual(termios.tcgetattr(self.slave), self.before)
        self.drain_output()
        self.assertNotIn(b'\x1b', self.output)
        self.assertIn(b'output must be a terminal', self.output)

    def test_ipc_loss_skips_nonterminal_stderr(self):
        target = self.root / 'stderr'
        with target.open('wb') as redirected:
            self.playing(stderr=redirected)
            pid = self.live_player()
            (self.root / 'disconnect').touch()
            self.assert_exited(pid, returncode=1, stderr=False)
        self.assertEqual(target.read_bytes(), b'')

    def test_ipc_loss_with_full_stderr_pipe(self):
        read_end, write_end = os.pipe()
        self.addCleanup(os.close, read_end)
        self.addCleanup(os.close, write_end)
        os.set_blocking(write_end, False)
        fill_output(write_end)
        os.set_blocking(write_end, True)
        self.playing(stderr=write_end)
        pid = self.live_player()
        (self.root / 'disconnect').touch()
        self.assert_exited(pid, returncode=1, stderr=False)
        self.assertTrue(os.get_blocking(write_end))

    def test_load_rejected(self):
        (self.root / 'reject').touch()
        self.load()
        self.expect('Cannot load file; check audio format')
        self.quit()

    def test_oversize_frame(self):
        (self.root / 'oversize').touch()
        self.load()
        self.expect('Lost mpv; retry file')
        self.quit()

    def test_load_timeout(self):
        (self.root / 'stall').touch()
        self.load()
        self.shows('Loading', 'empty.mp3')
        self.expect('Loading timed out; retry file', timeout=7)
        with self.assertRaises(ProcessLookupError):
            os.kill(int((self.root / 'pid').read_text()), 0)
        self.quit()

    def test_replace(self):
        self.playing()
        pid = int((self.root / 'pid').read_text())
        (self.root / 'next.mp3').touch()
        self.send('lnext.mp3\r')
        self.shows('Playing', 'next.mp3')
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)
        self.quit()

    def test_unseekable(self):
        (self.root / 'unseekable').touch()
        self.playing()
        self.expect('space pause')
        self.send('\x1b[C\x1b[D ')
        self.shows('Paused', 'Demo')
        self.quit()
        self.assertFalse(any(cmd[0] == 'seek' for cmd in self.commands()))

    def test_seek(self):
        self.playing()
        self.send('\x1b[C')
        self.expect('00:07')
        self.send('\x1b[D')
        self.expect('00:02')
        self.quit()

    def test_pause(self):
        self.playing()
        self.send('l qLnp\x1b[C\x1b[D')
        self.expect('File:  qLnp')
        self.send('\x1b')
        self.shows('Playing', 'Demo')
        self.send(' ')
        self.shows('Paused', 'Demo')
        self.send(' ')
        self.shows('Playing', 'Demo')
        self.quit()
        self.assertEqual(self.commands().count(['cycle', 'pause']), 2)
        self.assertFalse(any(cmd[0] == 'seek' for cmd in self.commands()))

    def test_paste(self):
        self.fake()
        name = 'Q L np.mp3'
        (self.root / name).touch()
        self.launch()
        self.send('l')
        self.expect('File: ')
        self.send(name)  # Native single-line paste arrives as ordinary input bytes.
        self.expect(f'File: {name}')
        self.send('\r')
        self.shows('Playing', name)
        self.quit()

    def test_play(self):
        self.fake()
        name = '-q " $(false);.mp3'
        path = self.root / name
        path.touch()
        self.launch()
        self.send(f'l{name}\r')
        self.shows('Playing', '')
        info = path.stat()
        self.assertEqual(json.loads((self.root / 'stdin').read_text()),
                         [info.st_dev, info.st_ino, True])
        self.shows('Playing', name)
        self.expect('00:01')
        self.expect('00:02')
        self.shows('Playing', 'Demo[2J')
        self.assertIn(['loadfile', 'fd://0', 'replace'], self.commands())
        args = json.loads((self.root / 'args').read_text())
        for flag in ['--input-terminal=no', '--no-config', '--load-scripts=no', '--ytdl=no', '--no-video',
                     '--access-references=no', '--autoload-files=no', '--demuxer=lavf',
                     '--demuxer-lavf-o=protocol_whitelist=none']:
            self.assertIn(flag, args)
        formats = next(a.split('=', 2)[2] for a in args
                       if a.startswith('--demuxer-lavf-o-append=format_whitelist='))
        self.assertTrue({'mp3', 'matroska', 'webm'}.issubset(formats.split(',')))
        self.assertTrue({'hls', 'concat', 'dash'}.isdisjoint(formats.split(',')))
        endpoint = next(a.split('=', 1)[1] for a in args if a.startswith('--input-ipc-server='))
        directory = Path(endpoint).parent
        self.assertEqual(directory.stat().st_mode & 0o777, 0o700)
        pid = int((self.root / 'pid').read_text())
        self.quit()
        self.assertFalse(directory.exists())
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)

    def test_cancel(self):
        self.fake()
        (self.root / 'q L np.mp3').touch()
        self.launch()
        self.send('lq L np.mp3')
        self.expect('File: q L np.mp3')
        self.send('\x1b')
        self.expect('Ready')
        self.quit()
        self.assertFalse((self.root / 'pid').exists())

    def test_missing_mpv(self):
        (self.root / 'empty.mp3').touch()
        self.launch()
        self.send('lempty.mp3\r')
        self.expect('Install mpv')
        self.quit()

    def private_tools(self):
        if sys.platform != 'darwin' or int(os.uname().release.split('.')[0]) < 24:
            self.skipTest('requires macOS 15 or later')
        root = self.root / 'data' / 'groovy-cli' / 'tools'
        programs = [root / 'mpv/v0.42.0/mpv.app/Contents/MacOS/mpv',
                    root / 'yt-dlp/2026.12.12/yt-dlp_macos', root / 'deno/v2.9.10/deno']
        for program in programs:
            program.parent.mkdir(parents=True, mode=0o700)
        return programs

    def test_private_playback_tools_for_links(self):
        mpv, ytdlp, deno = self.private_tools()
        self.fake()
        (self.root / 'mpv').rename(mpv)
        self.fake_extractor()
        (self.root / 'yt-dlp').rename(ytdlp)
        Path(self.tool('deno', '')).rename(deno)
        self.launch()
        self.send(f'l{LINK}\r')
        self.live_extractor()
        self.shows('Playing', 'Demo[2J')
        args = json.loads((self.root / 'args').read_text())
        self.assertIn(f'--script-opts-append=ytdl_hook-ytdl_path={ytdlp.resolve()}', args)
        self.assertIn(f'--ytdl-raw-options-append=js-runtimes=deno:{deno.resolve()}', args)
        self.quit()

    def test_system_tools_flag_skips_private_mpv(self):
        mpv, _, _ = self.private_tools()
        Path(self.tool('private', 'raise SystemExit("private mpv ran")')).rename(mpv)
        self.load(args=['--system-tools'])
        self.shows('Playing', 'Demo[2J')
        self.quit()

    def test_private_setup_is_offered_for_missing_mpv(self):
        self.private_tools()
        (self.root / 'empty.mp3').touch()
        self.launch()
        self.send('lempty.mp3\r')
        self.expect('groovy-cli setup')
        self.arm()
        self.send('n')
        self.expect('i install')
        self.quit()

    def test_install_runs_exact_command_after_i_and_y(self):
        self.fake()
        (self.root / 'mpv').rename(self.root / 'staged')
        expected = [[*command, 'mpv'] for command in self.fake_manager()]
        (self.root / 'empty.mp3').touch()
        self.launch()
        self.send('lempty.mp3\r')
        self.expect(' '.join(expected[0]))
        self.expect('i install')
        self.arm()
        self.assertEqual(self.installs(), [])
        self.send('y')
        self.expect('Password:')
        self.assert_on_normal_screen(b'Password:')
        # The line belongs to the installer; the `q` typed after it is dropped.
        self.send('secret q\rq')
        self.expect('Installed')
        self.read_for(0.3)
        self.assertIsNone(self.cli.poll(), 'type-ahead was replayed')
        self.assertGreater(self.output.rfind(ENTER), self.output.rfind(b'Password:'))
        self.output.clear()
        self.send('i')
        self.read_for(0.3)
        self.assertNotIn(b'Run it now?', self.output)
        self.assertEqual(self.installs(), expected)
        self.assertEqual(json.loads((self.root / 'typed').read_text()),
                         ['secret q\n', True, True])
        self.send(' ')
        self.shows('Playing', 'Demo[2J')
        self.quit()

    def test_install_needs_both_keys(self):
        self.fake_manager()
        (self.root / 'empty.mp3').touch()
        self.launch()
        self.send('lempty.mp3\r')
        self.expect('i install')
        self.send('y')  # No confirmation is pending.
        for cancel in ('n', 'q', '\r', '\x1b', 'i', '\x19'):  # \x19 is Ctrl-Y.
            with self.subTest(cancel=cancel):
                self.arm()
                self.send(cancel)
                self.expect('i install')
                self.send('y')
        self.read_for(0.3)
        self.assertEqual(self.installs(), [])
        self.quit()

    def test_pasted_or_hasty_keys_never_install(self):
        self.fake_manager()
        (self.root / 'empty.mp3').touch()
        self.launch()
        self.send('lempty.mp3\r')
        self.expect('i install')
        self.send('iy')  # Arrives at once, like a paste.
        self.read_for(0.5)
        self.send('y')  # The paste didn't leave a confirmation pending.
        self.read_for(0.3)
        self.assertEqual(self.installs(), [])
        self.send('i')
        self.expect('Run it now?')
        self.send('y')  # Too soon after the prompt.
        self.expect('i install')
        self.read_for(0.4)
        self.send('y')
        self.read_for(0.3)
        self.assertEqual(self.installs(), [])
        self.quit()

    def test_offer_screen_shows_input_errors(self):
        (self.root / 'empty.mp3').touch()
        self.launch()
        self.send('lempty.mp3\r')
        self.expect('Install mpv')
        self.send('lmissing\r')
        self.expect('Check the local file path')
        self.quit()

    def test_failed_install_is_reported(self):
        self.fake_manager()
        (self.root / 'fail').touch()
        (self.root / 'empty.mp3').touch()
        self.launch()
        self.send('lempty.mp3\r')
        self.expect('i install')
        self.confirm()
        self.expect('Password:')
        self.send('\r')
        self.expect('Install failed')
        self.expect('i install')
        self.quit()

    def test_no_package_manager_shows_url_only(self):
        self.fake_manager()
        (self.root / 'empty.mp3').touch()
        # A manager reachable only through a relative PATH entry doesn't count.
        self.extra_env['PATH'] = '.'
        self.launch()
        self.send('lempty.mp3\r')
        self.expect('https://mpv.io/installation/')
        self.expect('q quit')
        self.send('iy')
        self.read_for(0.3)
        for text in (b'i install', b'Run it now?', b'Command to install'):
            self.assertNotIn(text, self.output)
        self.assertEqual(self.installs(), [])
        self.quit()

    def test_missing_ytdlp_stops_links_before_mpv(self):
        self.fake()
        (self.root / 'yt-dlp').unlink()
        expected = [[*command, 'yt-dlp'] for command in self.fake_manager()]
        self.launch()
        self.send(f'l{LINK}\r')
        self.expect('Install yt-dlp and check PATH')
        self.expect('i install')
        self.assertFalse((self.root / 'pid').exists())
        self.confirm()
        self.expect('Password:')
        self.send('\r')
        self.expect('Installed')
        self.assertEqual(self.installs(), expected)
        self.quit()

    def test_local_playlist(self):
        self.fake()
        lists = self.root / 'lists'
        lists.mkdir()
        first, second, third = (lists / name for name in ('first.mp3', 'second song.mp3', 'third.mp3'))
        for path in (first, second, third):
            path.write_bytes(MP3_HEADER)
        (lists / 'mix.M3U').write_bytes(
            f'#EXTM3U\r\n\r\nfirst.mp3\r\nsecond song.mp3\r\n{third}\r\n'.encode())
        self.launch()
        self.send('llists/mix.M3U\r')
        self.shows('Playing', 'first.mp3', '1 of 3')
        self.expect('n/p track')
        self.send('p')  # No previous item.
        original = second.stat()
        renamed = second.with_suffix('.old')
        second.rename(renamed)
        second.touch()
        (self.root / 'eof').touch()
        self.shows('Playing', 'second song.mp3', '2 of 3')  # Fake mpv advances without a CLI command.
        self.expect('n/p track')
        self.send('n')
        self.shows('Playing', 'third.mp3', '3 of 3')
        self.expect('n/p track')
        self.send('np')  # No next item; previous should return to the second descriptor.
        self.shows('Playing', 'second song.mp3', '2 of 3')
        self.quit()
        plays = [json.loads(line) for line in (self.root / 'plays').read_text().splitlines()]
        self.assertEqual(plays, [[path.st_dev, path.st_ino] for path in
                                 (first.stat(), original, third.stat(), original)])
        commands = [cmd for cmd in self.commands()
                    if cmd[0] not in ('observe_property', 'request_log_messages')]
        self.assertEqual([cmd[0] for cmd in commands],
                         ['loadfile'] * 3 + ['playlist-play-index', 'playlist-next', 'playlist-prev'])
        self.assertTrue(all(cmd[2] == 'append' for cmd in commands[:3]))
        self.assertIn('--prefetch-playlist=no', json.loads((self.root / 'args').read_text()))

    def test_link_uses_extractor_and_url(self):
        self.fake()
        self.fake_extractor()
        self.launch()
        self.send(f'l{LINK}\r')
        _, extractor = self.live_extractor()
        self.shows('Playing', 'Demo[2J')
        args = json.loads((self.root / 'args').read_text())
        for flag in ['--no-config', '--load-scripts=yes', '--ytdl=yes',
                     '--ytdl-format=bestaudio/best', '--quiet',
                     '--input-terminal=no', '--no-video', '--idle=yes',
                     '--prefetch-playlist=no', '--autoload-files=no',
                     f'--script-opts-append=ytdl_hook-ytdl_path={self.root / "yt-dlp"}']:
            self.assertIn(flag, args)
        # Options unknown to older mpv go in an included file, where they aren't fatal.
        include = next(a.split('=', 1)[1] for a in args if a.startswith('--include='))
        optional = Path(include).read_text().splitlines()
        for name in ['console', 'osd-console', 'commands', 'select', 'context-menu', 'positioning']:
            self.assertIn(f'load-{name}=no', optional)
            self.assertNotIn(f'--load-{name}=no', args)
        # Keep mpv's list expansion so a video+list link queues the whole list.
        self.assertIn('--ytdl-raw-options=ignore-config=,no-cache-dir=,yes-playlist=', args)
        for flag in ['--access-references=no', '--ytdl=no', '--load-scripts=no']:
            self.assertNotIn(flag, args)
        load = next(cmd for cmd in self.commands() if cmd[0] == 'loadfile')
        self.assertEqual(load, ['loadfile', LINK, 'replace'])
        self.assertNotIn('fd://', (self.root / 'commands').read_text())
        self.send(' ')
        self.shows('Paused', 'Demo')
        self.quit()
        self.assert_extractor_exited(extractor)

    def test_links_are_generic_and_validated(self):
        self.playing()
        pid = (self.root / 'pid').read_text()
        before = self.commands()
        for bad, error in [
            ('https://', 'Unsupported link'),
            ('https://?x=1', 'Unsupported link'),
            ('https://#fragment', 'Unsupported link'),
            ('https:///path', 'Unsupported link'),
            ('https://:443/path', 'Unsupported link'),
            ('https://user@/path', 'Unsupported link'),
            ('https://[]/path', 'Unsupported link'),
            ('https://media.example.test:abc/path', 'Unsupported link'),
            ('https://media.example.test/has space', 'Unsupported link'),
            ('ftp://media.example.test/a', 'Unsupported link'),
            ('file:///tmp/a.mp3', 'Unsupported link'),
            ('javascript:alert(1)', 'Check the local file path'),
            ('data:audio/mp3;base64,AAAA', 'Check the local file path'),
        ]:
            with self.subTest(bad=bad):
                self.send(f'l{bad}\r')
                self.expect(error)
                self.assertEqual((self.root / 'pid').read_text(), pid)
                self.assertEqual(self.commands(), before)
        for link in ['http://localhost.invalid/a', 'https://media.example.test?x=1#y',
                     'https://[::1]:8080/a']:
            with self.subTest(link=link):
                self.send(f'l{link}\r')
                self.shows('Playing', 'Demo[2J', timeout=7)
        self.quit()

    def test_link_mpv_exits_first_with_live_extractor(self):
        self.fake()
        self.fake_extractor()
        self.launch()
        self.send(f'l{LINK}\r')
        player, extractor = self.live_extractor()
        self.shows('Playing', 'Demo[2J')
        (self.root / 'exit-first').touch()
        self.assert_exited(player, returncode=1)
        self.assertTrue((self.root / 'exiting').exists())
        self.assert_extractor_exited(extractor)

    def test_link_mpv_exits_before_ipc_with_live_extractor(self):
        self.fake()
        self.fake_extractor()
        (self.root / 'exit-before-ipc').touch()
        self.launch(before_exec=ignore_child_exit)
        self.send(f'l{LINK}\r')
        player, extractor = self.live_extractor()
        (self.root / 'exit-first').touch()
        self.expect('Cannot start mpv', timeout=2)
        with self.assertRaises(ProcessLookupError):
            os.kill(player, 0)
        self.assert_extractor_exited(extractor)
        self.quit()

    def test_link_playlist_redirect_continues_loading_and_navigates(self):
        self.fake()
        (self.root / 'expand-playlist').touch()
        self.launch()
        self.send(f'l{LINK}\r')
        self.shows('Loading', LINK, '1 of 2  0s')  # Only emitted after redirect.
        (self.root / 'resume-expansion').touch()
        self.shows('Playing', 'Link item 1', '1 of 2')
        self.expect('n/p track')
        self.send('N')
        self.shows('Playing', 'Link item 2', '2 of 2')
        self.expect('n/p track')
        self.send('P')
        self.shows('Playing', 'Link item 1', '1 of 2')
        self.quit()
        self.assertNotIn(b'Cannot play link', self.output)
        controls = [cmd for cmd in self.commands() if cmd[0] in ('playlist-next', 'playlist-prev')]
        self.assertEqual(controls, [['playlist-next', 'weak'], ['playlist-prev', 'weak']])
        plays = [json.loads(line) for line in (self.root / 'plays').read_text().splitlines()]
        self.assertEqual(plays, [f'{LINK}&item={i}' for i in (1, 2, 1)])

    def test_link_playlist_redirect_keeps_load_timeout(self):
        self.fake()
        (self.root / 'expand-playlist').touch()
        self.extra_env[LINK_TIMEOUT_ENV] = '3000'
        self.launch()
        self.send(f'l{LINK}\r')
        self.expect('Loading timed out; check link and network', timeout=15)
        self.quit()

    def test_link_playlist_starts_at_linked_video_with_position(self):
        self.fake()
        (self.root / 'list-12').touch()
        self.launch()
        self.send(f'l{LINK}\r')
        self.shows('Playing', 'Link item 3', '3 of 12')
        self.expect('n/p track')
        self.send('n')
        self.shows('Playing', 'Link item 4', '4 of 12')
        self.send('P')
        self.shows('Playing', 'Link item 3', '3 of 12')
        self.quit()
        plays = [json.loads(line) for line in (self.root / 'plays').read_text().splitlines()]
        self.assertEqual(plays, [f'{LINK}&item={i}' for i in (3, 4, 3)])

    def test_link_playlist_auto_advance_never_shows_previous_title(self):
        self.fake()
        (self.root / 'list-12').touch()
        (self.root / 'eof-gap').touch()
        self.launch()
        self.send(f'l{LINK}\r')
        self.shows('Playing', 'Link item 3', '3 of 12')
        before = len(self.output)
        (self.root / 'eof').touch()
        self.read_for(0.3)
        gap = self.output[before:].decode('utf-8', 'ignore')
        self.assertIn('Loading', gap)
        gap = gap[gap.index('Loading'):]  # Playing frames animate until the EOF arrives.
        self.assertIn('3 of 12', gap)
        self.assertNotIn('Link item 3', gap)
        (self.root / 'gap-release').touch()
        self.shows('Playing', 'Link item 4', '4 of 12')
        self.quit()

    def test_link_playlist_title_falls_back_to_media_title(self):
        self.fake()
        (self.root / 'list-12').touch()
        (self.root / 'media-only').touch()
        self.launch()
        self.send(f'l{LINK}\r')
        self.shows('Playing', 'Media item 3', '3 of 12')
        self.quit()

    def test_narrow_terminal_keeps_playlist_position(self):
        self.fake()
        (self.root / 'list-12').touch()
        self.resize(40)
        self.launch()
        self.send(f'l{LINK}\r')
        self.shows('Playing', 'Link item 3', '3 of 12')
        self.read_for(0.3)
        for line in self.frames()[-1].split('\r\n'):
            self.assertLessEqual(len(line), 39, line)
        self.quit()

    def test_link_failure_reports_actionable_error(self):
        self.fake()
        (self.root / 'reject').touch()
        self.launch()
        self.send(f'l{LINK}\r')
        self.expect('Cannot load link; check URL and yt-dlp')
        self.quit()

    def test_link_load_timeout_with_live_extractor(self):
        self.fake()
        self.fake_extractor()
        (self.root / 'hold-load').touch()
        self.extra_env[LINK_TIMEOUT_ENV] = '3000'
        self.launch()
        self.send(f'l{LINK}\r')
        player, extractor = self.live_extractor()
        started = time.monotonic()
        self.expect('Loading timed out; check link and network', timeout=15)
        # The override must still wait, not fail on the first poll.
        self.assertGreater(time.monotonic() - started, 2)
        self.assertEqual(json.loads((self.root / 'plays').read_text()), LINK)
        with self.assertRaises(ProcessLookupError):
            os.kill(player, 0)
        self.assert_extractor_exited(extractor)
        self.quit()

    def log_text(self):
        return (self.config / 'groovy-cli' / 'log').read_text()

    def assert_reported(self, *reason, secrets=()):
        """The screen names the log, and the log has the reason and no secrets."""
        log = self.log_text()
        for text in reason:
            self.assertIn(text, log)
        self.expect('Log: ')
        self.expect('groovy-cli/log')
        screen = self.output.decode('utf-8', 'ignore')
        for secret in secrets:
            self.assertNotIn(secret, log)
            self.assertNotIn(secret, screen)

    SECRETS = ('hunter2', 'SECRET1', 'SECRET2', 'SECRET3')
    TOOL_TEXT = ('\x1b]0;x\x07 https://u:hunter2@media.example.test/a?t=SECRET1 '
                 'url: /get?sig=SECRET2 token=SECRET3')

    def test_startup_failure_shows_exit_status_and_output(self):
        (self.root / 'startup-error').write_text('Error parsing option x ' + self.TOOL_TEXT)
        self.load()
        self.expect('Cannot start mpv')
        self.expect('exit status: 3')
        self.expect('Error parsing option x')
        self.assert_reported('exit status: 3', 'Error parsing option x', secrets=self.SECRETS)
        self.assertNotIn(b'\x1b]0;', self.output)
        self.quit()

    def test_unrunnable_mpv_has_its_own_reason(self):
        self.fake()
        (self.root / 'mpv').write_text('#!/nonexistent/interpreter\n')
        (self.root / 'empty.mp3').touch()
        self.launch()
        self.send('lempty.mp3\r')
        self.expect('cannot run mpv: ')
        self.assert_reported('cannot run mpv: ')
        self.assertNotIn(b'i install', self.output)
        self.quit()

    def test_ytdlp_error_is_shown_without_secrets(self):
        self.fake()
        (self.root / 'fail').write_text(json.dumps({'file_error': 'loading failed'}))
        (self.root / 'messages').write_text(json.dumps(
            [['error', 'ytdl_hook', 'ERROR: [generic] Private item ' + self.TOOL_TEXT]]))
        self.launch()
        self.send(f'l{LINK}\r')
        self.expect('Cannot play link')
        self.expect('[generic] Private item')
        self.assert_reported('[generic] Private item', 'loading failed', secrets=self.SECRETS)
        self.assertNotIn(b'\x1b]0;', self.output)
        self.assertIn(['request_log_messages', 'warn'], self.commands())
        self.quit()

    def test_audio_output_failure_is_named(self):
        (self.root / 'fail').write_text(
            json.dumps({'file_error': 'audio output initialization failed'}))
        self.load(args=('--debug',))
        self.expect('Cannot open audio output')
        self.expect('audio output initialization failed')
        self.assert_reported('audio output initialization failed')
        self.wait_commands(lambda cmd: cmd == ['request_log_messages', 'info'])
        self.quit()

    def test_rejected_load_shows_mpv_error(self):
        (self.root / 'reject').touch()
        self.load()
        self.expect('mpv rejected it: command failed')
        self.assert_reported('mpv rejected it: command failed')
        self.quit()

    def test_failure_fits_40_by_12(self):
        self.resize(40, 12)
        (self.root / 'fail').write_text(json.dumps({'file_error': 'loading failed'}))
        (self.root / 'messages').write_text(json.dumps(
            [['error', 'ffmpeg', 'No route to host ' + 'and more words ' * 30]]))
        self.load()
        self.expect('No route to host')
        self.expect('Log:')
        frame = self.last_frame()
        self.assertLessEqual(len(frame), 12, frame)
        self.assertIn('q quit', frame[-1])
        self.assertTrue(all(len(line) <= 39 for line in frame), frame)
        self.assertIn('groovy-cli/log', ''.join(line.strip() for line in frame))
        self.quit()

    def test_rejected_input_names_the_log_in_40_by_12(self):
        self.resize(40, 12)
        self.fake()
        (self.root / 'fail').write_text(json.dumps({'file_error': 'loading failed'}))
        (self.root / 'messages').write_text(json.dumps(
            [['error', 'ffmpeg', 'No route to host ' + 'and more words ' * 30]]))
        (self.root / 'a.mp3').write_bytes(MP3_HEADER)
        (self.root / 'bad.m3u').write_text('missing.mp3\n')
        self.launch()
        for first in (None, 'a.mp3'):  # On the Ready screen, then below a failure.
            if first:
                self.send(f'l{first}\r')
                self.expect('No route to host')
            self.send('lbad.m3u\r')
            self.expect('Playlist line 1')
            frame = self.last_frame()
            self.assertLessEqual(len(frame), 12, frame)
            self.assertIn('q quit', frame[-1] + frame[-2])
            self.assertTrue(all(len(line) <= 39 for line in frame), frame)
            text = ''.join(line.strip() for line in frame)
            self.assertEqual(text.count('Log:'), 1, frame)
            self.assertIn('groovy-cli/log', text)
        self.quit()

    def test_failed_queue_item_stays_in_the_log(self):
        self.fake()
        for name in ('a.mp3', 'b.mp3'):
            (self.root / name).write_bytes(MP3_HEADER)
        (self.root / 'q.m3u').write_text('a.mp3\nb.mp3\n')
        (self.root / 'fail').write_text(json.dumps({'index': 0, 'file_error': 'first is broken'}))
        self.launch()
        self.send('lq.m3u\r')
        self.shows('Playing', 'b.mp3', '2 of 2')
        self.assertIn('cannot play item: first is broken', self.log_text())
        self.quit()

    def test_chatty_mpv_does_not_churn_the_log(self):
        messages = [['warn', 'ffmpeg', f'noise {i}'] for i in range(500)]
        messages.append(['error', 'ffmpeg', 'huge ' + 'x' * 70000])
        messages.append(['error', 'ffmpeg', 'the last error'])
        (self.root / 'messages').write_text(json.dumps(messages))
        self.playing()
        self.send(' ')
        self.shows('Paused', 'Demo')
        deadline = time.monotonic() + 4
        while 'the last error' not in self.log_text() and time.monotonic() < deadline:
            self.read_for(0.05)
        log = self.log_text()
        self.assertIn('the last error', log)
        self.assertLess(log.count('noise'), 40)
        self.quit()

    def test_playlist_accepts_audio_headers_without_extension_match(self):
        self.fake()
        self.launch()
        # Header bytes only, not decodable media.
        for name, header in [('flac-track', b'fLaC' + bytes(8)),
                             ('rifx-track.wav', b'RIFX' + bytes(4) + b'WAVE')]:
            with self.subTest(name=name):
                (self.root / name).write_bytes(header)
                (self.root / 'mix.m3u').write_text(f'{name}\n')
                self.send('lmix.m3u\r')
                self.shows('Playing', name)
        self.quit()

    def test_invalid_playlist_keeps_existing_playback(self):
        self.playing()
        pid = (self.root / 'pid').read_text()
        before = self.commands()
        (self.root / 'nested.m3u').write_bytes(MP3_HEADER)
        (self.root / 'valid.mp3').write_bytes(MP3_HEADER)
        (self.root / 'disguised.mp3').write_text('#EXTM3U\nvalid.mp3\n')
        (self.root / 'plain.wav').write_text('This is not WAV data.\n')
        (self.root / 'unknown.bin').write_bytes(bytes(12))
        (self.root / 'directory.mp3').mkdir()
        os.mkfifo(self.root / 'pipe.mp3')
        cases = ['https://invalid.example/a', 'file:empty.mp3', 'nested.m3u',
                 'missing.mp3', 'directory.mp3', 'pipe.mp3', '/dev/null',
                 'disguised.mp3', 'plain.wav', 'unknown.bin']
        for entry in cases:
            (self.root / 'bad.m3u').write_text(f'# comment\nvalid.mp3\n{entry}\n')
            self.send('lbad.m3u\r')
            self.expect('Playlist line 3:')
            self.assertEqual((self.root / 'pid').read_text(), pid)
            self.assertEqual(self.commands(), before)
        self.send(' ')
        self.shows('Paused', 'Demo')
        self.quit()

    def test_playlist_navigation_during_load(self):
        self.fake()
        (self.root / 'hold-load').touch()
        for name in ('first.mp3', 'second.mp3'):
            (self.root / name).write_bytes(MP3_HEADER)
        (self.root / 'mix.m3u').write_text('first.mp3\nsecond.mp3\n')
        self.launch()
        self.send('lmix.m3u\r')
        self.shows('Loading', 'first.mp3', '1 of 2  0s')
        self.send('p \x1b[D\x1b[Cn')
        self.shows('Loading', 'second.mp3', '2 of 2  0s')
        self.send('n \x1b[D\x1b[Cp')
        self.shows('Loading', 'first.mp3', '1 of 2  0s')
        self.quit()
        controls = [cmd for cmd in self.commands() if cmd[0] in
                    ('playlist-next', 'playlist-prev', 'seek', 'cycle')]
        self.assertEqual(controls, [['playlist-next', 'weak'], ['playlist-prev', 'weak']])

    def test_loading_spinner_and_seconds(self):
        (self.root / 'hold-load').touch()
        self.load(args=['--minimal'])
        self.shows('Loading', 'empty.mp3', '1s')
        self.output.clear()
        self.read_for(0.4)
        self.assertGreaterEqual(len(self.spinner_frames()), 2)
        self.quit()

    def test_buffering_spinner(self):
        (self.root / 'buffer-hold').touch()
        self.load(args=['--minimal'])
        self.shows('Buffering', 'Demo[2J', timeout=4)
        self.output.clear()
        self.read_for(0.4)
        self.assertGreaterEqual(len(self.spinner_frames()), 2)
        self.quit()

    def test_state_glyphs(self):
        self.load()
        self.shows('▶ Playing', 'Demo[2J')
        self.send(' ')
        self.shows('⏸ Paused', 'Demo')
        self.send(' ')
        self.shows('▶ Playing', 'Demo')
        (self.root / 'eof').touch()
        self.expect('■ Finished')
        self.quit()

    def test_stop_and_replay(self):
        self.playing()
        old = self.live_player()
        self.expect('s stop')
        self.send('ls')  # While typing, s is text, not a command.
        self.expect('File: s')
        self.send('\x1b')
        self.shows('Playing', 'Demo')
        self.send('s')
        self.expect('■ Stopped')
        with self.assertRaises(ProcessLookupError):
            os.kill(old, 0)
        self.assertIsNone(self.cli.poll())  # The app stays open.
        self.send(' ')
        self.shows('▶ Playing', 'Demo[2J')
        self.assertNotEqual(int((self.root / 'pid').read_text()), old)
        self.assertEqual(len((self.root / 'plays').read_text().splitlines()), 2)
        self.quit()

    def test_finished_replay_reruns_preflight(self):
        self.playing()
        old = self.live_player()
        (self.root / 'eof').touch()
        self.expect('■ Finished')
        self.expect('space replay')
        self.send(' ')
        self.shows('▶ Playing', 'Demo[2J')
        with self.assertRaises(ProcessLookupError):
            os.kill(old, 0)
        self.quit()

    def test_bangla_title_is_shown_in_full(self):
        self.fake()
        title = 'কবিতা তুমি স্বপ্নচারিনী হয়ে | Kobita | James'
        (self.root / f'{title}.mp3').touch()
        (self.root / 'hold-load').touch()
        self.resize(80)
        self.launch()
        self.send(f'l{title}.mp3\r')
        self.shows('Loading', f'{title}.mp3')
        self.quit()

    def test_tiny_terminal_while_playing_never_scrolls(self):
        self.playing()
        self.output.clear()
        self.resize(20, 5)
        frame = self.last_frame(0.5)
        self.assertLessEqual(len(frame), 5, frame)
        for line in frame:
            self.assertLessEqual(len(line), 19, line)
        self.quit()

    def test_size_change_and_back_redraws(self):
        # Only a controlling terminal gets SIGWINCH.
        self.launch(controlling_terminal=True, args=['--minimal'])
        self.assert_silent()
        self.output.clear()
        self.resize(20, 5)
        self.resize(200)
        self.read_for(0.5)
        self.assertIn(FRAME, self.output)
        self.assert_silent()
        # The session ends with its leader, so the terminal's modes can't be read back.
        self.send('q')
        self.assertEqual(self.wait_exit(), 0)

    def test_narrow_terminal_truncates_long_name(self):
        self.fake()
        name = 'a-very-long-track-name-that-keeps-going-and-going-forever.mp3'
        (self.root / name).touch()
        (self.root / 'hold-load').touch()
        self.resize(60)
        self.launch()
        self.send(f'l{name}\r')
        self.expect('Loading', timeout=4)
        self.read_for(0.5)
        for frame in self.frames():
            for line in frame.split('\r\n'):
                self.assertLessEqual(len(line), 59, line)
        last = self.frames()[-1]
        for text in ('…', 's stop', 'q quit'):
            self.assertIn(text, last)
        self.quit()

    def test_space_between_queue_items_does_not_replay(self):
        self.fake()
        (self.root / 'eof-gap').touch()
        for name in ('first.mp3', 'second.mp3'):
            (self.root / name).write_bytes(MP3_HEADER)
        (self.root / 'mix.m3u').write_text('first.mp3\nsecond.mp3\n')
        self.launch()
        self.send('lmix.m3u\r')
        self.shows('Playing', 'first.mp3', '1 of 2')
        self.expect('n/p track')
        (self.root / 'eof').touch()
        self.shows('Loading', 'first.mp3', '1 of 2')  # Between items: not Finished.
        self.assertNotIn('space replay', self.pending.decode('utf-8', 'ignore'))
        self.send(' ')
        self.read_for(0.3)
        (self.root / 'gap-release').touch()
        self.shows('Playing', 'second.mp3', '2 of 2')
        self.quit()
        plays = [json.loads(line) for line in (self.root / 'plays').read_text().splitlines()]
        self.assertEqual(len(plays), 2)

    def test_queue_opens_moves_and_jumps(self):
        self.fake()
        (self.root / 'list-12').touch()
        self.launch()
        self.send(f'l{LINK}\r')
        self.shows('Playing', 'Link item 3', '3 of 12')
        self.send('\t')
        self.expect('Queued 6')  # Rows 1-7 fetched by index.
        self.send('\x1b[B\x1b[B')
        self.expect('›     5  Queued 5')
        self.send('\r')
        self.shows('Playing', 'Link item 5', '5 of 12')
        self.send('\t')
        self.expect('tab queue')
        self.assertNotIn('Queue ·', self.frames()[-1])
        self.quit()
        commands = self.commands()
        self.assertIn(['playlist-play-index', 4], commands)
        asked = [cmd[1] for cmd in commands if cmd[0] == 'get_property']
        self.assertEqual(len(asked), len(set(asked)))  # Each row is asked once.
        self.assertLess(len(asked), 12)

    def test_queue_navigation_repaints_without_blanking(self):
        self.fake()
        (self.root / 'list-12').touch()
        self.launch()
        self.send(f'l{LINK}\r')
        self.shows('Playing', 'Link item 3', '3 of 12')
        self.output.clear()
        self.send('\t')
        for key in ['\x1b[B'] * 6 + ['\x1b[A'] * 3:
            self.send(key)
            self.read_for(0.15)
        self.send('\t')  # The shorter frame must erase the rows below it.
        self.send(' ')
        self.read_for(0.5)  # Paused: the last frame is complete.
        data = bytes(self.output)
        data = data[max(0, data.find(BEGIN)):]
        line = rb'[^\x1b\r\n]*\x1b\[K'
        frame = (re.escape(FRAME) + rb'(?=[^\x1b]*\S)(?:' + line + rb'\r\n)*' + line
                 + rb'\x1b\[J' + re.escape(END))
        self.assertRegex(data, rb'\A(?:' + frame + rb')+\Z')
        self.assertGreaterEqual(data.count(FRAME), 8)
        self.assert_silent()
        self.quit()

    def test_large_queue_frames_arrive_without_stalling(self):
        # A macOS PTY takes 1 KiB at a time; the rest must not wait for a poll.
        self.fake()
        (self.root / 'list-12').touch()
        (self.root / 'long-titles').touch()
        self.launch()
        self.send(f'l{LINK}\r')
        self.shows('Playing', 'Link item 3', '3 of 12')
        self.send('\t')
        self.read_for(0.5)
        self.output.clear()
        chunks = []  # Where each read ends in the output, and when it arrived.
        deadline = time.monotonic() + 1.5
        while time.monotonic() < deadline:
            if select.select([self.master], [], [], 0.2)[0]:
                self.read_output()
                chunks.append((len(self.output), time.monotonic()))

        def arrived(offset):
            return next(at for end, at in chunks if end > offset)

        frames = list(re.finditer(re.escape(FRAME) + b'.*?' + re.escape(END), self.output, re.S))
        self.assertTrue(frames)
        self.assertGreater(min(len(f[0]) for f in frames), 1024)
        took = sorted(arrived(f.end() - 1) - arrived(f.start()) for f in frames)
        self.assertLess(took[len(took) // 2], 0.04, took)
        self.quit()

    def test_local_queue_shows_file_names(self):
        self.fake()
        for name in ('first.mp3', 'second.mp3'):
            (self.root / name).write_bytes(MP3_HEADER)
        (self.root / 'mix.m3u').write_text('first.mp3\nsecond.mp3\n')
        self.launch()
        self.send('lmix.m3u\r')
        self.shows('Playing', '', '1 of 2')
        self.send('\t')
        self.expect('▶   1')
        self.expect('2  ')
        self.quit()

    def test_color_flags_and_no_color(self):
        for args, env, colored in [([], '', True), ([], '1', False),
                                   (['--no-color'], '', False), (['--color'], '1', True)]:
            with self.subTest(args=args, env=env):
                self.output.clear()
                self.pending = b''
                self.extra_env['NO_COLOR'] = env
                self.launch(args=args)
                self.assertEqual(b'\x1b[2m' in self.output, colored)
                self.quit()

    def test_playlist_bounds(self):
        self.fake()
        self.launch()
        (self.root / 'valid.mp3').write_bytes(MP3_HEADER)
        for data, error in [(b'#' * (64 * 1024 + 1), 'Playlist exceeds 64 KiB'),
                            (b'valid.mp3\n' * 65, 'Playlist exceeds 64 entries')]:
            (self.root / 'big.m3u').write_bytes(data)
            self.send('lbig.m3u\r')
            self.expect(error)
        self.quit()
        self.assertFalse((self.root / 'pid').exists())

    def test_reject_playlist_and_uri(self):
        self.fake()
        self.launch()
        for name in ['list.M3U8', 'list.pls', 'file:empty.mp3']:
            (self.root / name).touch()
            self.send(f'l{name}\r')
            self.expect('Check the local file path')
        self.quit()
        self.assertFalse((self.root / 'pid').exists())

    def test_invalid(self):
        self.launch()
        os.mkfifo(self.root / 'pipe')
        for path in ['', '.', '/dev/null', 'pipe', 'missing']:
            self.send(f'l{path}\r')
            self.expect('Check the local file path')
        self.quit()

    def test_cli_source_uses_playback_preflight(self):
        (self.root / 'update').write_bytes(MP3_HEADER)
        self.fake()
        self.launch(args=('--minimal', '--', 'update'), ready='Playing')
        self.quit()

    def test_cli_source_shows_preflight_error(self):
        self.launch(args=('--minimal', 'missing.m3u'), ready='readable local file')
        self.quit()

    @unittest.skipUnless(sys.platform == 'darwin', 'requires private tool pins')
    def test_ytdlp_path_list_separator_is_rejected(self):
        self.fake()
        data = self.root / 'colon:directory'
        self.home_env['XDG_DATA_HOME'] = str(data)
        private = data / 'groovy-cli/tools/yt-dlp/2099.01.01/yt-dlp_macos'
        private.parent.mkdir(parents=True)
        private.touch(mode=0o700)
        self.launch(args=('--minimal', LINK), ready='yt-dlp path cannot be passed to mpv')
        self.quit()
        self.assertFalse((self.root / 'pid').exists())

    def test_cli_source_offers_the_missing_tool(self):
        self.launch(args=('--minimal', LINK), ready='Install mpv and yt-dlp')
        self.quit()

    def command(self, *args, cli=CLI, **env):
        return subprocess.run([str(cli), *args], cwd=self.root, input=b'y\ny\n',
                              capture_output=True, timeout=15,
                              env=dict(os.environ, PATH=str(self.root), **(self.home_env | env)))

    def test_version_and_doctor(self):
        for flag in ('-v', '--version'):
            done = self.command(flag)
            self.assertEqual((done.returncode, done.stdout), (0, b'groovy-cli 0.4.0\n'))
        missing = self.command('doctor')
        self.assertEqual(missing.returncode, 1)
        self.assertIn(b'mpv: FAIL: missing', missing.stdout)
        self.fake()
        self.tool('yt-dlp', 'print("extractor fixture")')
        self.tool('deno', 'import time; time.sleep(60)')
        ready = self.command('doctor')
        self.assertEqual(ready.returncode, 0, ready.stderr)
        for text in (b'groovy-cli 0.4.0', b'mpv fixture', b'extractor fixture', b'system',
                     b'timed out', b'mpv IPC: OK', b'Audio output: OK (fixture-audio)'):
            self.assertIn(text, ready.stdout)

    def standalone(self):
        binary = Path(self.home_env['HOME']).resolve() / '.local/bin/groovy-cli'
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_bytes(Path(CLI).read_bytes())
        binary.chmod(0o700)
        return binary

    def test_uninstall_never_consumes_a_pipe_confirmation(self):
        binary = self.standalone()
        done = self.command('uninstall', cli=binary)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn(str(binary).encode(), done.stdout)
        self.assertTrue(binary.is_file())

    def test_uninstall_explains_group_writable_install_directory(self):
        binary = self.standalone()
        binary.parent.chmod(0o775)
        result = self.command('uninstall', cli=binary)
        self.assertIn(b'chmod g-w', result.stderr)
        self.assertTrue(binary.is_file())

    def test_cargo_install_is_not_modified(self):
        binary = self.standalone()
        for args in [('update',), ('update', '--check'), ('uninstall',)]:
            done = self.command(*args, cli=binary, CARGO_INSTALL_ROOT=str(binary.parent.parent))
            self.assertNotEqual(done.returncode, 0)
            self.assertIn(b'cargo install', done.stderr)
        self.assertTrue(binary.is_file())

    def uninstall_terminal(self, binary, clear):
        self.cli = subprocess.Popen([str(binary), 'uninstall'], cwd=self.root,
                                    stdin=self.slave, stdout=self.slave, stderr=self.slave,
                                    env=dict(os.environ, PATH=str(self.root), **self.home_env))
        self.addCleanup(self.stop, self.cli)
        self.expect('Uninstall groovy-cli? [y/N]')
        self.send('y\n')
        self.expect('Also remove history and settings? [y/N]')
        self.send(clear + '\n')
        return self.wait_exit()

    def test_uninstall_removes_only_known_files_and_keeps_settings_by_default(self):
        binary = self.standalone()
        base = Path(self.home_env['XDG_DATA_HOME']).resolve()
        self.home_env['XDG_DATA_HOME'] = str(base)
        settings = self.config / 'groovy-cli/history'
        settings.parent.mkdir(parents=True)
        settings.write_text('keep')
        tools = base / 'groovy-cli/tools'
        private = tools / 'deno/v1.2.3/deno'
        private.parent.mkdir(parents=True)
        private.touch(mode=0o700)
        keep = tools / 'deno/v5.6.7/unknown'
        keep.parent.mkdir()
        keep.write_text('keep')
        outside = self.root / 'outside'
        outside.write_text('keep')
        (private.parent / 'link').symlink_to(outside)
        self.assertEqual(self.uninstall_terminal(binary, ''), 0, self.output)
        self.assertFalse(binary.exists())
        self.assertFalse(private.parent.exists())
        for file in (settings, keep, outside):
            self.assertEqual(file.read_text(), 'keep')

    def test_uninstall_resolves_bases_but_not_app_directories(self):
        for linked_app in (True, False):
            with self.subTest(linked_app=linked_app):
                binary = self.standalone()
                data_base = self.root / 'real-data'
                config_base = self.root / 'real-config'
                config_base.mkdir(exist_ok=True)
                history = config_base / 'groovy-cli/history'
                private = data_base / 'groovy-cli/tools/deno/v1.2.3/deno'
                if linked_app:
                    private.parent.mkdir(parents=True)
                    private.touch(mode=0o700)
                    Path(self.home_env['XDG_DATA_HOME']).symlink_to(data_base)
                    self.config.symlink_to(config_base)
                    (config_base / 'groovy-cli').symlink_to(self.root)
                    self.assertNotEqual(self.uninstall_terminal(binary, 'y'), 0)
                    self.assertTrue(binary.is_file())
                    self.assertTrue(private.is_file())
                    binary.unlink()
                    (config_base / 'groovy-cli').unlink()
                else:
                    history.parent.mkdir()
                    history.write_text('fixture')
                    for log in (history.with_name('log'), history.with_name('log.1')):
                        log.write_text('fixture')
                    self.assertEqual(self.uninstall_terminal(binary, 'y'), 0, self.output)
                    self.assertFalse(private.exists())
                    self.assertEqual(os.listdir(history.parent), [])
                    self.assertTrue(self.config.is_symlink())
                    self.assertTrue(Path(self.home_env['XDG_DATA_HOME']).is_symlink())

    def test_uninstall_refuses_linked_tools_directory(self):
        binary = self.standalone()
        base = Path(self.home_env['XDG_DATA_HOME']).resolve()
        self.home_env['XDG_DATA_HOME'] = str(base)
        app = base / 'groovy-cli'
        app.mkdir(parents=True)
        outside = self.root / 'outside'
        outside.mkdir()
        (app / 'tools').symlink_to(outside)
        self.assertNotEqual(self.uninstall_terminal(binary, ''), 0)
        self.assertTrue(binary.is_file())
        self.assertTrue(outside.is_dir())
        self.assertTrue((app / 'tools').is_symlink())

    def test_update_uses_tagged_verified_archive_and_rolls_back(self):
        binary = self.standalone()
        self.home_env['HOME'] = str(Path(self.home_env['HOME']).resolve())
        arch = {'arm64': 'aarch64', 'aarch64': 'aarch64', 'x86_64': 'x86_64'}[platform.machine()]
        target = 'apple-darwin' if sys.platform == 'darwin' else 'unknown-linux-gnu'
        asset = f'groovy-cli-{arch}-{target}.tar.gz'
        repo = '/mehedibangladeshi/groovy-cli/releases'
        routes = {}
        requests = []

        class Release(http.server.BaseHTTPRequestHandler):
            def serve_route(self):
                requests.append(self.path)
                status, payload = routes.get(self.path, (404, b''))
                self.send_response(status)
                if status == 302:
                    self.send_header('Location', payload)
                    payload = b''
                self.send_header('Content-Length', str(len(payload)))
                self.end_headers()
                if self.command == 'GET':
                    self.wfile.write(payload)

            do_HEAD = do_GET = serve_route

            def log_message(self, *_):
                pass

        server = http.server.HTTPServer(('127.0.0.1', 0), Release)
        self.addCleanup(server.server_close)
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        self.addCleanup(worker.join)
        self.addCleanup(server.shutdown)
        base = f'http://127.0.0.1:{server.server_port}'
        latest = repo + '/latest'
        tag = 'v0.5.0'
        routes[latest] = (302, base + repo + '/tag/' + tag)
        archive = repo + '/download/' + tag + '/' + asset
        sums = repo + '/download/' + tag + '/SHA256SUMS'
        def update(*args, system='1'):
            return self.command('update', *args, cli=binary, GROOVY_CLI_DEBUG_RELEASE_BASE=base,
                                GROOVY_CLI_SYSTEM_TOOLS=system)

        def payload(data, member='groovy-cli'):
            with io.BytesIO() as dest:
                with tarfile.open(fileobj=dest, mode='w:gz') as tar:
                    entry = tarfile.TarInfo(member)
                    entry.mode = 0o755
                    entry.size = len(data)
                    tar.addfile(entry, io.BytesIO(data))
                buf = dest.getvalue()
            routes[archive] = (200, buf)
            routes[sums] = (200, f'{hashlib.sha256(buf).hexdigest()}  {asset}\n'.encode())

        old = binary.read_bytes()
        check = update('--check')
        self.assertEqual(check.returncode, 0, check.stderr)
        self.assertIn(b'0.4.0 -> 0.5.0', check.stdout)
        self.assertEqual(requests, [latest])
        self.assertEqual(binary.read_bytes(), old)
        self.assertEqual(list(binary.parent.iterdir()), [binary])
        routes[latest] = (302, base + '/other/project/releases/tag/' + tag)
        self.assertIn(b'Invalid latest-release redirect', update('--check').stderr)

        routes[latest] = (302, base + repo + '/tag/v0.2.0')
        current = update()
        self.assertEqual(current.returncode, 0, current.stderr)
        self.assertIn(b'up to date', current.stdout)
        routes[latest] = (302, base + repo + '/tag/' + tag)

        good = b'#!/bin/sh\n[ "$1" = setup ] && echo "new-binary-setup:$GROOVY_CLI_UPDATE_SETUP"\n'
        payload(good)
        valid_sums = routes[sums]
        routes[sums] = (200, (('0' * 64) + '  ' + asset + '\n').encode())
        bad = update()
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn(b'Checksum mismatch', bad.stderr)
        self.assertTrue((binary.parent / '.groovy-cli-operation.lock').is_file())
        self.assertEqual(binary.read_bytes(), old)
        self.assertIn(archive, requests)
        self.assertIn(sums, requests)
        routes[sums] = valid_sums

        payload(good, '../outside')
        self.assertNotEqual(update().returncode, 0)
        self.assertEqual(binary.read_bytes(), old)
        payload(b'#!/bin/sh\nexit 13\n')
        self.assertNotEqual(update().returncode, 0)
        self.assertEqual(binary.read_bytes(), old)
        payload(good)
        if sys.platform == 'darwin':
            yt = '/yt-dlp/yt-dlp/releases'
            version = '2099.02.03'
            folder_asset = 'yt-dlp_macos.zip'
            extractor = b'#!/bin/sh\n[ "$1" = --version ] && echo fixture-version\n'
            routes[yt + '/latest'] = (302, base + yt + '/tag/' + version)
            release_path = yt + '/download/' + version + '/'
            with io.BytesIO() as dest:
                with zipfile.ZipFile(dest, 'w') as archive_file:
                    entry = zipfile.ZipInfo('yt-dlp_macos')
                    entry.external_attr = 0o100755 << 16
                    archive_file.writestr(entry, extractor)
                buf = dest.getvalue()
            routes[release_path + folder_asset] = (200, buf)
            tools = Path(self.home_env['XDG_DATA_HOME']) / 'groovy-cli/tools'
            for fixture in ('mpv/v0.42.0/mpv.app/Contents/MacOS/mpv', 'deno/v2.9.10/deno'):
                executable = tools / fixture
                executable.parent.mkdir(parents=True)
                executable.touch(mode=0o700)
            routes[release_path + 'SHA2-256SUMS'] = (200, f'{hashlib.sha256(buf).hexdigest()}  {folder_asset}\n'.encode())
            routes[latest] = (302, base + repo + '/tag/v0.3.0')
            requests.clear()
            self.assertEqual(update('--check', system='0').returncode, 0)
            self.assertEqual(requests, [latest])

            # No installed private extractor, and upstream's latest is the pin.
            pin = '2026.12.12'
            pin_path = yt + '/download/' + pin + '/'
            routes[pin_path + folder_asset] = routes[release_path + folder_asset]
            routes[pin_path + 'SHA2-256SUMS'] = routes[release_path + 'SHA2-256SUMS']
            routes[yt + '/latest'] = (302, base + yt + '/tag/' + pin)
            first = update(system='0')
            self.assertEqual(first.returncode, 0, first.stderr)
            pinned = tools / 'yt-dlp' / pin / 'yt-dlp_macos'
            self.assertEqual(pinned.read_bytes(), extractor)

            routes[yt + '/latest'] = (302, base + yt + '/tag/' + version)
            current = update(system='0')
            self.assertEqual(current.returncode, 0, current.stderr)
            self.assertEqual(binary.read_bytes(), old)
            private = tools / 'yt-dlp' / version / 'yt-dlp_macos'
            self.assertEqual(private.read_bytes(), extractor)
            self.assertFalse(pinned.parent.exists())
            previous_mpv = tools / 'mpv/v0.0.1'
            previous_mpv.mkdir()
            setup = self.command('setup', GROOVY_CLI_UPDATE_SETUP='keep')
            self.assertEqual(setup.returncode, 0, setup.stderr)
            self.assertIn(f'yt-dlp {version}'.encode(), setup.stdout)
            self.assertNotIn(b'could not warm up', setup.stderr)
            self.assertEqual(private.read_bytes(), extractor)
            self.assertTrue(previous_mpv.is_dir())
            prune = self.command('setup', GROOVY_CLI_UPDATE_SETUP='prune')
            self.assertEqual(prune.returncode, 0, prune.stderr)
            self.assertFalse(previous_mpv.exists())

            routes[latest] = (302, base + repo + '/tag/' + tag)
            latest_yt = '2099.03.04'
            routes[yt + '/latest'] = (302, base + yt + '/tag/' + latest_yt)
            routes[yt + '/download/' + latest_yt + '/' + folder_asset] = (200, buf)
            routes[yt + '/download/' + latest_yt + '/SHA2-256SUMS'] = (200, f'{"0" * 64}  {folder_asset}\n'.encode())
            success = update(system='0')
            self.assertIn(b'Warning: ', success.stderr)
            self.assertIn(b'Checksum mismatch', success.stderr)
            self.assertEqual(private.read_bytes(), extractor)
        else:
            success = update()
        self.assertEqual(success.returncode, 0, success.stderr)
        self.assertIn(b'new-binary-setup:keep', success.stdout)
        self.assertIn(b'new-binary-setup:prune', success.stdout)
        self.assertLess(success.stdout.index(b'setup:keep'), success.stdout.index(b'setup:prune'))
        self.assertEqual(binary.read_bytes(), good)

    def test_help_flag_needs_no_terminal_or_mpv(self):
        for flag in ('-h', '--help'):
            with self.subTest(flag=flag):
                done = subprocess.run(
                    [CLI, flag], cwd=self.root, stdin=subprocess.DEVNULL,
                    capture_output=True, timeout=5,
                    env=dict(os.environ, **self.home_env, PATH=str(self.root)))
                self.assertEqual((done.returncode, done.stderr), (0, b''))
                self.assertNotIn(b'\x1b', done.stdout)
                for text in ('Groovy CLI', 'A CLI-first audio player for local files and online streams.',
                             'Usage: groovy-cli', 'GROOVY_CLI_MINIMAL=1', '--minimal', '--no-color',
                             'open a file or link', 'minimal mode (remembered)', 'recent history'):
                    self.assertIn(text, done.stdout.decode())
        self.assertFalse(self.config.exists())

    def test_help_screen_toggles_while_playing(self):
        self.playing()
        self.expect('h help')
        self.send('h')
        for text in ('minimal mode: off', 'open a file or link', 'pause / replay', 'seek',
                     'next / previous track', 'enter play)', 'close help', 'quit'):
            self.expect(text)
        self.send(' s')  # Help only takes h, esc, m and q.
        self.read_for(0.3)
        for close in ('h', '\x1b'):
            self.send(close)
            self.shows('Playing', 'Demo')
            self.send('h')
            self.expect('close help')
        self.send('q')
        self.assertEqual(self.cli.wait(timeout=3), 0)
        self.assertFalse(any(cmd[0] == 'cycle' for cmd in self.commands()))
        self.assertFalse(self.marker.exists())

    def test_h_and_m_are_letters_while_typing(self):
        self.launch()
        self.send('lhm')
        self.expect('File: hm')
        self.send('\x1b')
        self.expect('Ready')
        self.quit()
        self.assertEqual(os.listdir(self.marker.parent), ['log'])

    def test_narrow_terminal_drops_help_hint_first(self):
        self.resize(20)
        self.launch()
        self.assertNotIn('h help', self.frames()[-1])
        self.quit()

    def minimal_shows(self, state, args=()):
        self.pending = b''
        self.launch(args=args)
        self.send('h')
        self.expect(f'minimal mode: {state}')

    def test_minimal_mode_is_remembered(self):
        self.minimal_shows('off')
        self.send('m')
        self.expect('minimal mode: on')
        self.quit()
        self.assertEqual(self.marker.read_bytes(), b'')
        self.minimal_shows('on')
        self.send('M')
        self.expect('minimal mode: off')
        self.quit()
        self.assertFalse(self.marker.exists())
        self.assertTrue(self.marker.parent.is_dir())

    def test_minimal_for_one_run_writes_nothing(self):
        for args, value in ((['--minimal'], ''), ([], '1')):
            with self.subTest(args=args, value=value):
                self.extra_env['GROOVY_CLI_MINIMAL'] = value
                self.minimal_shows('on', args)
                self.quit()
                self.assertEqual(os.listdir(self.marker.parent), ['log'])

    def test_migrates_settings_with_private_permissions(self):
        old = self.config / 'groovy-play'
        old.mkdir(parents=True)
        (old / 'minimal').touch()
        (old / 'minimal').chmod(0o644)
        (old / 'history').write_text('[]')
        (old / 'history').chmod(0o644)
        self.minimal_shows('on')
        self.quit()
        new = self.config / 'groovy-cli'
        self.assertEqual((new / 'minimal').read_bytes(), b'')
        self.assertEqual((new / 'history').read_text(), '[]')
        for name in ('minimal', 'history'):
            self.assertEqual((new / name).stat().st_mode & 0o777, 0o600)
        self.assertFalse(old.exists())

    def test_migration_fills_missing_file_in_preexisting_cli_dir(self):
        old = self.config / 'groovy-play'
        old.mkdir(parents=True)
        (old / 'minimal').write_text('from 0.2.0')
        (old / 'history').write_text('newer')
        new = self.config / 'groovy-cli'
        new.mkdir()
        (new / 'history').write_text('[]')
        self.minimal_shows('on')
        self.quit()
        self.assertEqual((new / 'minimal').read_text(), 'from 0.2.0')
        self.assertEqual((new / 'history').read_text(), '[]')
        self.assertFalse((old / 'minimal').exists())
        self.assertEqual((old / 'history').read_text(), 'newer')

    def test_migration_accepts_group_writable_config_directories(self):
        old = self.config / 'groovy-play'
        old.mkdir(parents=True)
        self.config.chmod(0o775)
        old.chmod(0o775)
        (old / 'minimal').touch()
        self.launch()
        self.quit()
        self.assertTrue(self.marker.is_file())
        self.assertFalse(old.exists())

    def test_migration_rejects_world_writable_config_directories(self):
        old = self.config / 'groovy-play'
        old.mkdir(parents=True)
        (old / 'minimal').touch()
        for directory in (self.config, old):
            with self.subTest(directory=directory):
                directory.chmod(0o777)
                self.forget()
                self.launch()
                self.quit()
                self.assertFalse(self.marker.exists())
                self.assertTrue((old / 'minimal').is_file())
                directory.chmod(0o775)

    def test_migration_through_linked_config_base(self):
        target = self.root / 'settings'
        old = target / 'groovy-play'
        old.mkdir(parents=True)
        (old / 'minimal').touch()
        (old / 'history').write_text('[]')
        self.config.symlink_to(target, target_is_directory=True)
        self.launch()
        self.quit()
        self.assertTrue(self.config.is_symlink())
        self.assertFalse(old.exists())
        self.assertTrue((target / 'groovy-cli' / 'minimal').is_file())
        self.assertEqual((target / 'groovy-cli' / 'history').read_text(), '[]')

    def test_normal_settings_work_through_linked_config_base(self):
        target = self.root / 'settings'
        target.mkdir()
        self.config.symlink_to(target, target_is_directory=True)
        self.seed(('link', 'Saved station', LINK))
        self.minimal_shows('off')
        self.send('m')
        self.expect('minimal mode: on')
        self.send('r')
        self.expect('Saved station')
        self.quit()
        self.assertTrue((target / 'groovy-cli' / 'minimal').is_file())
        self.forget()
        self.minimal_shows('on')
        self.quit()

    def test_migration_leaves_conflicts_and_nonregular_files_alone(self):
        old = self.config / 'groovy-play'
        new = self.config / 'groovy-cli'
        old.mkdir(parents=True)
        new.mkdir()
        (old / 'history').write_text('old')
        (new / 'history').write_text('[]')
        os.mkfifo(old / 'minimal')
        (old / 'unrelated').write_text('keep')
        self.launch()
        self.quit()
        self.assertEqual((new / 'history').read_text(), '[]')
        self.assertEqual((old / 'history').read_text(), 'old')
        self.assertFalse((new / 'minimal').exists())
        self.assertTrue((old / 'minimal').exists())
        self.assertEqual((old / 'unrelated').read_text(), 'keep')

    def test_migration_does_not_follow_directory_links(self):
        other = self.root / 'other'
        other.mkdir()
        legacy = other / 'history'
        legacy.write_text('[]')
        self.config.mkdir()
        old = self.config / 'groovy-play'
        new = self.config / 'groovy-cli'
        old.symlink_to(other, target_is_directory=True)
        self.launch()
        self.quit()
        self.assertTrue(old.is_symlink())
        self.assertEqual(os.listdir(new), ['log'])
        (new / 'log').unlink()
        new.rmdir()
        self.assertEqual(legacy.read_text(), '[]')
        old.unlink()
        old.mkdir()
        (old / 'minimal').touch()
        new.symlink_to(other, target_is_directory=True)
        self.forget()
        self.launch()
        self.quit()
        self.assertTrue((old / 'minimal').is_file())
        self.assertFalse((other / 'minimal').exists())

    def test_migration_does_not_follow_file_links(self):
        old = self.config / 'groovy-play'
        new = self.config / 'groovy-cli'
        old.mkdir(parents=True)
        new.mkdir()
        private = self.root / 'private'
        private.write_text('keep')
        (old / 'history').symlink_to(private)
        (old / 'minimal').touch()
        (new / 'minimal').symlink_to(self.root / 'missing')
        self.launch()
        self.quit()
        self.assertTrue((old / 'history').is_symlink())
        self.assertFalse((new / 'history').exists())
        self.assertTrue((old / 'minimal').is_file())
        self.assertTrue((new / 'minimal').is_symlink())
        self.assertEqual(private.read_text(), 'keep')

    def test_relative_xdg_config_home_is_ignored(self):
        self.extra_env['XDG_CONFIG_HOME'] = 'relative'
        self.minimal_shows('off')
        self.send('m')
        self.expect('minimal mode: on')
        self.quit()
        self.assertTrue((self.root / 'home/.config/groovy-cli/minimal').is_file())
        self.assertFalse((self.root / 'relative').exists())

    def test_minimal_write_failure_is_only_a_message(self):
        self.config.write_text('keep')  # A file where the directory would go.
        self.minimal_shows('off')
        self.send('m')
        self.expect('minimal mode: on (not saved)')
        self.quit()
        self.assertEqual(self.config.read_text(), 'keep')

    def last_frame(self, settle=0.3):
        self.read_for(settle)
        return self.frames()[-1].split('\r\n')

    def forget(self):
        """Drop everything an earlier run printed."""
        self.drain_output()
        self.output.clear()
        self.pending = b''

    def assert_silent(self):
        self.read_for(0.3)
        self.output.clear()
        self.read_for(0.6)
        self.assertEqual(bytes(self.output), b'')

    def header(self, frame):
        return self.below_logo(frame.split('\r\n'))[0]

    def headers(self, state, seconds=0.6):
        self.output.clear()
        self.read_for(seconds)
        return [h for h in map(self.header, self.frames()) if state in h]

    def test_logo_is_on_top_of_every_screen(self):
        self.playing()
        for keys, text in [('', 'Playing'), ('l', 'File: '), ('\x1b', 'Playing'),
                           ('h', 'close help'), ('hs', 'Stopped')]:
            with self.subTest(text=text):
                self.send(keys)
                self.expect(text)
                frame = self.last_frame()
                self.assertEqual(frame[:2], LOGO)
                self.assertIn(text, '\n'.join(frame))
        self.quit()

    def test_minimal_has_no_logo_animation_or_bars(self):
        self.load(args=['--minimal'])
        self.shows('▶ Playing', 'Demo')
        self.assert_silent()
        self.send('h')
        self.expect('close help')
        text = self.output.decode('utf-8', 'ignore')
        self.assertFalse(set('▁▂▃▄▅▆▇█▀') & set(text))
        self.send('hm')  # Leaving minimal mode brings the logo back, without a startup.
        self.expect(LOGO[1])
        self.quit()

    def test_logo_needs_room(self):
        for columns, rows, logo in [(60, 40, LOGO), (59, 40, STACKED), (24, 40, STACKED),
                                    (23, 40, [PLAIN]), (11, 40, [PLAIN]), (80, 5, LOGO),
                                    (80, 4, [PLAIN]), (40, 7, STACKED), (40, 6, [PLAIN]),
                                    (10, 40, []), (80, 3, [])]:
            with self.subTest(columns=columns, rows=rows):
                self.forget()
                self.resize(columns, rows)
                self.launch(ready='Ready')
                self.read_for(1.6)
                frame = self.last_frame()
                if logo:
                    self.assertEqual(frame[:len(logo)], logo, frame)
                    self.assertIn('Ready', frame[len(logo)])
                else:
                    self.assertIn('Ready', frame[0])
                self.assertLessEqual(max(len(f.split('\r\n')) for f in self.frames()), rows)
                self.quit()

    def test_ready_tagline_only_when_it_fits(self):
        for columns, rows, shown in [(80, 6, True), (80, 5, False), (20, 40, False)]:
            with self.subTest(columns=columns, rows=rows):
                self.forget()
                self.resize(columns, rows)
                self.launch()
                frame = self.last_frame()
                self.assertEqual('   Your CLI, Your audio.' in frame, shown)
                if shown:
                    self.assertEqual(frame[-1], '   Your CLI, Your audio.')
                    self.assertIn('Groovy CLI', frame[2])
                self.quit()

    def test_queue_beats_logo_on_a_short_terminal(self):
        self.fake()
        (self.root / 'list-12').touch()
        self.resize(80, 7)
        self.launch()
        self.send(f'l{LINK}\r')
        self.shows('Playing', 'Link item 3', '3 of 12')
        self.send('\t')
        self.expect('Queue ·')
        frame = self.last_frame()
        self.assertNotEqual(frame[:2], LOGO)
        self.assertIn('›', frame[-1])
        self.assertLessEqual(max(len(f.split('\r\n')) for f in self.frames()), 7)
        self.quit()

    def intro(self, number, **kwargs):
        self.extra_env[INTRO_ENV] = str(number)
        self.launch(ready=INTROS[number], **kwargs)

    def assert_fits(self, columns, rows):
        for frame in self.frames():
            lines = frame.split('\r\n')
            self.assertLessEqual(len(lines), rows, frame)
            for line in lines:
                self.assertLess(len(re.sub('\x1b\\[[0-9;]*m', '', line)), columns, frame)

    def test_every_startup_animation_settles_into_the_logo(self):
        for number in INTROS:
            for columns, rows, logo in [(80, 24, LOGO), (40, 12, STACKED)]:
                with self.subTest(number=number, columns=columns):
                    self.forget()
                    self.resize(columns, rows)
                    self.intro(number)
                    self.expect('q quit', timeout=3)
                    self.assertGreaterEqual(len(set(self.frames())), 10)
                    self.assertEqual(self.last_frame()[:len(logo)], logo)
                    self.assert_fits(columns, rows)
                    self.assertNotIn(b'\x1b[2J', self.output)
                    self.assert_silent()
                    self.quit()

    def test_every_launch_animates_by_default(self):
        del self.home_env[INTRO_ENV]
        self.launch()
        self.assertGreaterEqual(len(set(self.frames())), 10)
        self.quit()

    def test_a_key_ends_startup_and_still_acts(self):
        for number in INTROS:
            for key, text in [('l', 'File: '), ('h', 'close help')]:
                with self.subTest(number=number, key=key):
                    self.forget()
                    self.intro(number)
                    self.send(key)
                    self.expect(text, timeout=0.4)
                    self.assertEqual(self.last_frame(0.1)[:2], LOGO)
                    if key == 'l':
                        self.send('\x1b')
                        self.expect('Ready')  # Esc and q together would read as Alt-q.
                    self.quit()
        self.forget()
        self.intro(1)
        self.quit()

    def test_keys_typed_during_startup_are_kept(self):
        self.intro(2)
        self.send('labc')
        self.expect('File: abc', timeout=0.4)
        self.send('\x1b')
        self.expect('Ready')
        self.quit()

    def test_no_startup_animation_when_minimal_or_tiny(self):
        for columns, rows, args in [(80, 24, ['--minimal']), (23, 24, []), (80, 4, []),
                                    (40, 6, [])]:
            with self.subTest(columns=columns, rows=rows, args=args):
                self.forget()
                self.resize(columns, rows)
                self.extra_env[INTRO_ENV] = '1'
                self.launch(args=args, ready='Ready')
                self.read_for(0.5)
                self.assertEqual(len(set(self.frames())), 1, self.frames())
                self.quit()

    def test_resize_during_startup_is_safe(self):
        for number in INTROS:
            with self.subTest(number=number):
                self.forget()
                self.resize(80, 24)
                self.intro(number)
                for columns, rows in [(40, 12), (24, 7), (10, 2), (200, 40), (60, 5)]:
                    self.resize(columns, rows)
                    self.read_for(0.1)
                self.read_for(1.2)
                self.assertEqual(self.last_frame()[:2], LOGO)
                self.assert_silent()
                self.quit()

    def test_startup_animation_honors_color_choice(self):
        for number in INTROS:
            with self.subTest(number=number):
                self.forget()
                self.intro(number)
                self.expect('q quit', timeout=3)
                self.assertNotRegex(bytes(self.output), rb'\x1b\[[0-9;]*m')
                self.quit()
                self.forget()
                self.intro(number, args=['--color'])
                self.expect('quit', timeout=3)
                self.assertRegex(bytes(self.output), rb'\x1b\[3[1-6]m')
                self.quit()

    def test_loading_wave_keeps_seconds(self):
        (self.root / 'hold-load').touch()
        self.load()
        self.shows('Loading', 'empty.mp3', '1s')
        self.assertGreaterEqual(len(set(self.headers('Loading'))), 3)
        self.assertEqual(self.spinner_frames(), set())
        self.quit()

    def test_bars_bounce_freeze_and_disappear(self):
        self.playing()
        self.assertGreaterEqual(len(set(self.headers('▶ Playing'))), 3)
        self.send(' ')
        self.shows('⏸ Paused', 'Demo')
        self.assert_silent()
        self.send('h')
        self.expect('close help')
        self.send('h')
        self.shows('⏸ Paused', 'Demo')
        paused = self.header(self.frames()[-1])
        self.assertRegex(paused, '⏸ Paused  [▁▂▃▄▅▆▇█]{5}')
        self.send('s')
        self.expect('■ Stopped')
        self.assertNotRegex(self.header('\r\n'.join(self.last_frame())), '[▁▂▃▄▅▆▇█]')
        self.assert_silent()
        self.quit()

    def test_buffering_bars_are_flat(self):
        (self.root / 'buffer-hold').touch()
        self.load()
        self.shows('… Buffering  ▁▁▁▁▁', 'Demo[2J')
        self.quit()

    def test_error_stutters_once(self):
        (self.root / 'reject').touch()
        self.load()
        self.expect('Cannot load file; check audio format')
        self.read_for(1)  # The frames follow the message.
        text = self.output.decode('utf-8', 'ignore')
        for bars in STUTTER:
            self.assertIn(bars, text)
        self.assert_silent()
        for keys in ('h', 'h', 'l', '\x1b'):
            self.send(keys)
            self.read_for(0.2)
        text = self.output.decode('utf-8', 'ignore')
        self.assertIn('close help', text)
        for bars in STUTTER:
            self.assertNotIn(bars, text)
        self.quit()

    def history(self):
        path = self.config / 'groovy-cli' / 'history'
        return json.loads(path.read_text()) if path.is_file() else []

    def remembered(self):
        return [(e['kind'], e['name'], e['source']) for e in self.history()]

    def wait_history(self, expected, timeout=4):
        deadline = time.monotonic() + timeout
        while self.remembered() != expected and time.monotonic() < deadline:
            self.read_for(0.05)
        self.assertEqual(self.remembered(), expected)

    def seed(self, *entries):
        path = self.config / 'groovy-cli' / 'history'
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps([dict(zip(('kind', 'name', 'source'), e)) for e in entries]))
        return path

    def local(self, name):
        return os.path.join(os.path.realpath(self.root), name)

    def test_recent_records_started_playback_newest_first(self):
        self.fake()
        (self.root / 'untitled').touch()
        for name in ('a.mp3', 'b.mp3'):
            (self.root / name).write_bytes(MP3_HEADER)
        self.launch()
        a = ('file', self.local('a.mp3'), self.local('a.mp3'))
        b = ('file', self.local('b.mp3'), self.local('b.mp3'))
        link = ('link', LINK, LINK)
        self.send('la.mp3\r')
        self.wait_history([a])
        path = self.config / 'groovy-cli' / 'history'
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.send(f'l{LINK}\r')
        self.wait_history([link, a])
        self.send('lb.mp3\r')
        self.wait_history([b, link, a])
        self.send('l./a.mp3\r')  # Reopening moves it to the top.
        self.wait_history([a, b, link])
        self.assertEqual(sorted(os.listdir(path.parent)), ['history', 'log'])
        self.quit()

    def test_recent_ignores_failed_and_unstarted_loads(self):
        self.fake()
        (self.root / 'a.mp3').touch()
        self.launch()
        self.send('ltypo.mp3\r')
        self.expect('Check the local file path')
        (self.root / 'reject').touch()
        self.send('la.mp3\r')
        self.expect('Cannot load file')
        (self.root / 'reject').unlink()
        (self.root / 'hold-load').touch()
        self.send(f'l{LINK}\r')
        self.shows('Loading', LINK)
        self.send('s')
        self.expect('Stopped')
        self.quit()
        self.assertEqual(os.listdir(self.marker.parent), ['log'])

    def test_recent_keeps_ten_and_track_titles_without_controls(self):
        self.fake()
        older = [('link', f'n{i}', f'{LINK}&n={i}') for i in range(10)]
        self.seed(*older)
        self.launch()
        self.send(f'l{LINK}\r')
        self.wait_history([('link', 'Demo[2J', LINK), *older[:9]])
        self.quit()

    def test_recent_names_playlists(self):
        self.fake()
        (self.root / 'a.mp3').write_bytes(MP3_HEADER)
        (self.root / 'b.mp3').write_bytes(MP3_HEADER)
        (self.root / 'named.m3u').write_text('#EXTM3U\n#PLAYLIST: Road\x1b trip \na.mp3\nb.mp3\n')
        (self.root / 'plain.m3u').write_text('a.mp3\n')
        self.launch()
        named = ('playlist', 'Road trip', self.local('named.m3u'))
        plain = ('playlist', 'plain.m3u', self.local('plain.m3u'))
        self.send('lnamed.m3u\r')
        self.wait_history([named])
        self.send('lplain.m3u\r')
        self.wait_history([plain, named])
        (self.root / 'list-12').touch()
        self.send(f'l{LINK}\r')
        first = ('playlist', 'Link item 3', LINK)  # No playlist title: the first track.
        self.wait_history([first, plain, named])
        self.shows('Playing', 'Link item 3', '3 of 12')
        self.send('n')
        self.shows('Playing', 'Link item 4', '4 of 12')
        self.read_for(0.3)
        self.assertEqual(self.remembered(), [first, plain, named])
        (self.root / 'playlist-title').write_text('My mix')
        self.send(f'l{LINK}&x=1\r')
        self.wait_history([('playlist', 'My mix', f'{LINK}&x=1'), first, plain, named])
        (self.root / 'list-12').unlink()  # Even a one-item list keeps its own name.
        self.send(f'l{LINK}&x=2\r')
        self.wait_history([('playlist', 'My mix', f'{LINK}&x=2'),
                           ('playlist', 'My mix', f'{LINK}&x=1'), first, plain, named])
        self.quit()

    def test_recent_screen_lists_and_replays_while_music_plays(self):
        self.playing()
        pid = (self.root / 'pid').read_text()
        gone = ('file', 'Gone song', self.local('gone.mp3'))
        link = ('link', 'A link\x1b[31m', LINK)
        self.seed(gone, link)
        self.send('r')
        self.expect('Recent')
        self.expect('› 1  Gone song')
        self.expect('2  A link[31m')
        self.expect('↑↓ select  enter play  d remove  x clear  esc close')
        row = next(l for l in self.last_frame() if 'Gone song' in l)
        self.assertTrue(row.endswith(' file'), row)
        self.assertEqual(len(row), 80, row)
        for close in ('r', '\x1b'):
            self.send(close)
            self.shows('Playing', 'Demo')
            self.send('r')
            self.expect('Gone song')
        self.send('\r')  # A missing file: the usual error; playback and entry stay.
        self.expect('Check the local file path')
        self.assertEqual((self.root / 'pid').read_text(), pid)
        self.assertEqual(self.remembered(), [gone, link])
        self.send('r\x1b[B\r')
        self.wait_history([('link', 'Demo[2J', LINK), gone])
        self.assertNotEqual((self.root / 'pid').read_text(), pid)
        self.assertIn(['loadfile', LINK, 'replace'], self.commands())
        self.quit()

    def test_recent_remove_and_clear(self):
        entries = [('link', name, f'{LINK}&n={name}') for name in ('one', 'two', 'three')]
        self.seed(*entries)
        self.launch()
        self.send('r')
        self.expect('three')
        self.send('\x1b[Bd')
        self.expect('› 2  three')
        self.wait_history([entries[0], entries[2]])
        for cancel in ('n', '\r', 'q', 'x'):
            self.send('x')
            self.expect('Clear all?')
            self.send(cancel)
            self.expect('x clear')
        self.send('y')  # Nothing pending.
        self.read_for(0.3)
        self.assertEqual(self.remembered(), [entries[0], entries[2]])
        self.send('xy')
        self.expect('Nothing played yet')
        self.wait_history([])
        self.send('d\r')
        self.send('r')
        self.expect('Ready')
        self.quit()
        self.assertFalse((self.root / 'pid').exists())

    def test_recent_hints_help_and_empty_list(self):
        self.launch()
        self.assertTrue(any('r recent' in line for line in self.last_frame()))
        self.send('h')
        self.expect('recent history')
        self.send('r')  # From help too.
        self.expect('Nothing played yet')
        self.send('\x1b')
        self.expect('Ready')
        self.send('lr')
        self.expect('File: r')
        self.send('\x1b')
        self.expect('Ready')
        self.quit()
        self.assertEqual(os.listdir(self.marker.parent), ['log'])

    def test_recent_fits_a_small_terminal(self):
        self.seed(*[('playlist', f'{i} ' + 'long name ' * 12, f'{LINK}&n={i}') for i in range(10)])
        for columns, rows, args in [(40, 6, []), (24, 3, ['--minimal']), (80, 40, [])]:
            with self.subTest(columns=columns, rows=rows):
                self.forget()
                self.resize(columns, rows)
                self.launch(args=args, ready='q quit' if columns > 30 else 'Ready')
                self.send('r')
                self.expect('Recent')
                self.send('\x1b[B' * 12)
                frame = self.last_frame()
                self.assertTrue(any(l.startswith('   › 10  ') for l in frame), frame)
                self.assertLessEqual(len(frame), rows, frame)
                for line in frame:
                    self.assertLessEqual(len(line), columns - 1, line)
                self.assertEqual(frame[:2] == LOGO, rows == 40, frame)
                self.quit()

    def test_recent_survives_hostile_files(self):
        self.fake()
        (self.root / 'a.mp3').touch()
        path = self.seed()
        target = self.root / 'target'
        target.write_text('keep')
        good = {'kind': 'link', 'name': 'Good', 'source': LINK}
        for case in ('garbage', 'deep', 'oversized', 'entries', 'fifo', 'symlink', 'directory'):
            with self.subTest(case=case):
                if case == 'garbage':
                    path.write_bytes(b'\xff\x00{')
                elif case == 'deep':
                    path.write_text('[' * 100000)
                elif case == 'oversized':
                    path.write_text(json.dumps([good]) + ' ' * (1 << 20))
                elif case == 'entries':
                    bad = [1, None, {}, dict(good, kind='evil'), dict(good, source='a\nb'),
                           dict(good, source=''), dict(good, name=5)]
                    path.write_text(json.dumps([*bad, good]))
                else:
                    path.unlink()
                    if case == 'fifo':
                        os.mkfifo(path)
                    elif case == 'symlink':
                        path.symlink_to(target)
                    else:
                        path.mkdir()
                self.forget()
                self.launch()
                self.send('r')
                self.expect('› 1  Good' if case == 'entries' else 'Nothing played yet')
                if case != 'entries':
                    self.send('\x1b')
                    self.expect('Ready')  # Esc and l together would read as Alt-l.
                    self.send('la.mp3\r')
                    self.shows('Playing', 'Demo')
                    if case != 'directory':
                        self.wait_history([('file', 'Demo[2J', self.local('a.mp3'))])
                        self.assertFalse(path.is_symlink())
                self.quit()
                self.assertEqual(target.read_text(), 'keep')

    def test_recent_without_a_config_directory(self):
        self.home_env = {'HOME': '', 'XDG_CONFIG_HOME': '', 'GROOVY_CLI_MINIMAL': ''}
        self.playing()
        self.send('r')
        self.expect('Nothing played yet')
        self.quit()
        self.assertFalse((self.root / 'groovy-cli').exists())
        self.assertFalse((self.root / '.config').exists())

    def settings_mode(self, name):
        return (self.config / 'groovy-cli' / name).stat().st_mode & 0o777

    def playlist(self):
        self.fake()
        for name in ('a.mp3', 'b.mp3', 'c.mp3'):
            (self.root / name).write_bytes(MP3_HEADER)
        (self.root / 'mix.m3u').write_text('a.mp3\nb.mp3\nc.mp3\n')
        self.launch()
        self.send('lmix.m3u\r')
        self.shows('Playing', 'a.mp3', '1 of 3')

    def mpv_args(self):
        return json.loads((self.root / 'args').read_text())

    def test_volume_steps_clamps_mutes_and_is_remembered(self):
        self.playing()
        volume = self.config / 'groovy-cli' / 'volume'
        self.assertIn('--volume=100', self.mpv_args())
        self.send('+')
        self.expect('Volume 100%')
        self.send('--')
        self.expect('Volume 90%')
        self.send('=')
        self.expect('Volume 95%')
        self.send('0')
        self.expect('muted')
        self.send('0')
        self.expect('Volume 95%')
        self.wait_commands(lambda cmd: cmd[0] == 'set_property', 10)
        self.quit()
        sent = [cmd[1:] for cmd in self.commands() if cmd[0] == 'set_property']
        self.assertEqual(sent, [['volume', 100], ['mute', False], ['volume', 95], ['mute', False],
                                ['volume', 90], ['mute', False], ['volume', 95], ['mute', False],
                                ['mute', True], ['mute', False]])
        self.assertEqual(volume.read_text(), '95')
        self.assertEqual(self.settings_mode('volume'), 0o600)
        self.forget()
        self.launch()
        self.send('-' * 30)
        self.expect('Volume 0%')
        self.send('la.mp3+-0zob')  # Typed text, not commands.
        self.expect('File: a.mp3+-0zob')
        self.send('\x1b')
        self.expect('Ready')
        self.send('lempty.mp3\r')
        self.shows('Playing', 'Demo')
        self.assertIn('--volume=0', self.mpv_args())
        self.quit()

    def test_volume_file_is_untrusted(self):
        self.fake()
        (self.root / 'empty.mp3').touch()
        path = self.config / 'groovy-cli' / 'volume'
        path.parent.mkdir(parents=True)
        target = self.root / 'target'
        target.write_text('30')
        for text in ('101', '-5', 'loud', '5' * 1000, None):
            with self.subTest(text=text):
                path.unlink(missing_ok=True)
                path.symlink_to(target) if text is None else path.write_text(text)
                self.forget()
                self.launch()
                self.send('lempty.mp3\r')
                self.shows('Playing', 'Demo')
                self.assertIn('--volume=100', self.mpv_args())
                self.quit()
        self.launch()
        self.send('-')
        self.expect('Volume 95%')
        self.quit()
        self.assertFalse(path.is_symlink())
        self.assertEqual(target.read_text(), '30')

    def test_shuffle_reorders_the_queue_and_repeat_cycles(self):
        self.playlist()
        self.send('z')
        self.shows('shuffle', 'a.mp3', '3 of 3')
        self.send('\t')
        self.expect('1  c.mp3')
        self.expect('▶   3  a.mp3')
        self.send('\tz')
        self.shows('Playing', 'a.mp3', '1 of 3')
        self.send('o')
        self.expect('repeat all')
        self.send('o')
        self.expect('repeat one')
        self.send('o')
        self.expect('Repeat off')
        self.send('o')
        self.expect('repeat all')
        self.send('ln.mp3\x1b')
        self.expect('Playing')
        self.wait_commands(lambda cmd: cmd[0] == 'set_property', 8)
        self.quit()
        commands = self.commands()
        self.assertEqual([c[0] for c in commands if c[0].startswith('playlist-')][-2:],
                         ['playlist-shuffle', 'playlist-unshuffle'])
        loops = [c[1:] for c in commands if c[0] == 'set_property']
        self.assertEqual(loops[:4], [['loop-playlist', 'inf'], ['loop-file', 'no'],
                                     ['loop-playlist', 'no'], ['loop-file', 'inf']])

    def positions(self):
        return [e.get('position') for e in self.history()]

    def wait_positions(self, expected):
        deadline = time.monotonic() + 4
        while self.positions() != expected and time.monotonic() < deadline:
            self.read_for(0.05)
        self.assertEqual(self.positions(), expected)

    def advance(self, seconds):
        # Renamed into place: the fake must not see the file before its content.
        (self.root / 'advance.tmp').write_text(str(seconds))
        (self.root / 'advance.tmp').replace(self.root / 'advance')
        self.expect(f'{seconds // 60:02}:{seconds % 60:02}')

    def long_item(self, duration=1000):
        self.fake()
        (self.root / 'duration').write_text(str(duration))
        (self.root / 'a.mp3').write_bytes(MP3_HEADER)
        self.launch()
        self.send('la.mp3\r')
        self.shows('Playing', 'Demo')

    def reopen(self):
        self.forget()
        self.launch()
        self.send('la.mp3\r')
        self.shows('Playing', 'Demo')

    def test_resume_saves_resumes_and_starts_over(self):
        self.long_item()
        self.advance(300)
        self.wait_positions([300])
        self.advance(320)  # Too close to the last write to be worth another.
        self.read_for(0.3)
        self.assertEqual(self.positions(), [300])
        self.quit()
        self.assertEqual(self.positions(), [320])
        path = self.config / 'groovy-cli' / 'history'
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.reopen()
        self.expect('Resumed at 05:20')
        # Before `advance`, or the answer to this seek could come after it.
        self.wait_commands(['seek', 320, 'absolute'].__eq__)
        self.send('b')
        self.wait_positions([None])
        self.wait_commands(['seek', 0, 'absolute'].__eq__)
        self.advance(400)
        self.send('s')  # Stop saves.
        self.expect('Stopped')
        self.assertEqual(self.positions(), [400])
        self.send(' ')
        self.expect('Resumed at 06:40')
        self.wait_commands(['seek', 400, 'absolute'].__eq__)
        self.advance(410)
        self.send(f'l{LINK}\r')  # Switching saves.
        self.wait_positions([None, 410])
        self.quit()

    def test_resume_is_cleared_near_the_end_and_when_finished(self):
        self.long_item()
        self.advance(500)
        self.wait_positions([500])
        self.advance(975)
        self.wait_positions([None])
        self.advance(600)
        self.wait_positions([600])
        (self.root / 'eof').touch()
        self.expect('Finished')
        self.wait_positions([None])
        self.quit()

    def test_resume_skips_short_items_and_playlists(self):
        self.long_item(599)
        self.advance(300)
        self.quit()
        self.assertEqual(self.positions(), [None])
        (self.root / 'duration').write_text('1000')
        (self.root / 'mix.m3u').write_text('a.mp3\n')
        self.forget()
        self.launch()
        self.send('lmix.m3u\r')
        self.shows('Playing', 'Demo')
        self.advance(300)
        self.quit()
        self.assertEqual(self.positions(), [None, None])

    def test_new_keys_are_in_help(self):
        self.launch()
        self.send('h')
        for text in ('volume / mute', 'shuffle / repeat', 'start over'):
            self.expect(text)
        self.quit()

    def test_help_fits_40_by_12(self):
        self.resize(40, 12)
        self.launch(ready='Ready')
        self.send('h')
        self.expect('Help')
        frame = self.last_frame()
        self.assertLessEqual(len(frame), 12, frame)
        text = '\n'.join(frame)
        for part in ('open a file', 'pause / replay', 'seek', 'stop', 'next / previous',
                     'queue', 'recent history', 'minimal mode', 'volume / mute',
                     'shuffle / repeat / start over', 'close help / quit'):
            self.assertIn(part, text)
        self.quit()

    def test_indicators_and_start_over_fit_40_columns(self):
        self.resize(40, 12)
        self.playlist()
        self.send('z0o')
        self.shows('Playing', '', 'shfl rep:all mute 3 of 3')
        self.quit()
        (self.root / 'duration').write_text('1000')
        self.seed(('file', 'a', self.local('a.mp3')))
        path = self.config / 'groovy-cli' / 'history'
        path.write_text(json.dumps([dict(self.history()[0], position=300)]))
        self.forget()
        self.launch(ready='Ready')
        self.send('la.mp3\r')
        self.expect('Resumed at 05:00')
        self.read_for(5.5)  # The note is gone; the hint stays.
        self.assertIn('b start over', self.last_frame()[-1])
        self.quit()

    def test_quit(self):
        self.launch()
        self.assertNotEqual(termios.tcgetattr(self.slave), self.before)
        self.quit()


if __name__ == '__main__':
    unittest.main()
