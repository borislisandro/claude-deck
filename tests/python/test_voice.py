"""Voice prompts from the shortcut to the launch: the real binary with a stand-in recorder,
media player (gdbus), speech to text and daemon, in a private home. No microphone, no bus.

Run with:  python3 -m unittest discover -s tests/python   (needs `cargo build` first)
"""
import json
import os
import shutil
import signal
import socket
import subprocess
import tempfile
import threading
import time
import unittest

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..')
BIN = os.environ.get('CLAUDE_DECK_BIN') or os.path.join(ROOT, 'target', 'debug', 'claude-deck')

# Half a second of quiet, a second of noise, then quiet until stopped; or nothing at all.
PAREC = '''#!/usr/bin/python3 -I
import os, sys, time
silent = os.path.exists(os.environ['FAKE_DIR'] + '/no-sound')
t = 0
while True:
    if silent: time.sleep(1); continue
    loud = 10 <= t < 30
    sys.stdout.buffer.write((b'\\x00\\x20\\x00\\xe0' if loud else b'\\x20\\x00\\xe0\\xff') * 400); sys.stdout.buffer.flush()
    t += 1; time.sleep(0.05 if t > 40 else 0.01)
'''
GDBUS = '''#!/bin/sh
case "$*" in
  *ListNames*) echo "(['org.mpris.MediaPlayer2.stuck', 'org.mpris.MediaPlayer2.music'],)";;
  *stuck*) echo "timeout $4" >> "$FAKE_DIR/calls"; sleep 1; exit 1;;
  *PlaybackStatus*) echo "(<'Playing'>,)";;
  *Player.Pause*) echo pause >> "$FAKE_DIR/calls";;
  *Player.Play*) echo play >> "$FAKE_DIR/calls";;
esac
'''
STT = '''#!/bin/sh
echo $$ >> "$FAKE_DIR/stt.pids"
sleep "$(cat "$FAKE_DIR/stt-takes" 2>/dev/null || echo 0)"
echo "in project b, add a test"
'''


@unittest.skipUnless(os.path.exists(BIN) or os.environ.get('CI'), 'build the binary first')
class VoiceTest(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix='cdvo-', dir='/tmp')
        self.addCleanup(shutil.rmtree, self.d, True)
        env = {'PATH': f'{self.d}/bin:/usr/bin:/bin', 'FAKE_DIR': self.d}
        for k, v in (('HOME', 'h'), ('XDG_RUNTIME_DIR', 'r'), ('XDG_CONFIG_HOME', 'c'), ('XDG_STATE_HOME', 's'), ('XDG_DATA_HOME', 'd')):
            os.makedirs(f'{self.d}/{v}', mode=0o700)
            env[k] = f'{self.d}/{v}'
        self.env = env
        os.makedirs(f'{self.d}/bin')
        for name, text in (('parec', PAREC), ('gdbus', GDBUS), ('stt', STT)):
            with open(f'{self.d}/bin/{name}', 'w') as f:
                f.write(text)
            os.chmod(f'{self.d}/bin/{name}', 0o755)
        for p in ('project-a', 'project-b'):
            os.makedirs(f'{self.d}/h/code/{p}/.git')
        os.makedirs(f'{self.d}/c/claude-deck')
        with open(f'{self.d}/c/claude-deck/config.json', 'w') as f:
            json.dump({'project_roots': ['~/code'], 'voice': {'sounds': False, 'stt_command': [f'{self.d}/bin/stt', '{wav}'], 'silence_ms': 500}}, f)
        os.makedirs(f'{self.d}/r/claude-deck', mode=0o700)
        self.sock = f'{self.d}/r/claude-deck/voice.sock'
        self.launched, self.launch_takes = [], 0
        self.fake_daemon()

    def fake_daemon(self):
        s = socket.socket(socket.AF_UNIX)
        s.bind(f'{self.d}/r/claude-deck/daemon.sock')
        s.listen(8)
        self.addCleanup(s.close)

        def answer(c):
            with c, c.makefile('rw') as f:
                line = f.readline()
                if line:
                    req = json.loads(line)
                    if req['op'] == 'launch':
                        time.sleep(self.launch_takes)
                        self.launched.append(req)
                    f.write('{"ok":true}\n')

        def serve():
            while True:
                try:
                    c, _ = s.accept()
                except OSError:
                    return
                threading.Thread(target=answer, args=(c,), daemon=True).start()

        threading.Thread(target=serve, daemon=True).start()

    def start(self):
        p = subprocess.Popen([BIN, 'voice'], env=self.env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

        def end():
            if p.poll() is None:
                p.kill()
            p.wait()
            p.stdout.close()

        self.addCleanup(end)
        return p

    def ask(self, op):
        with socket.socket(socket.AF_UNIX) as s:
            s.connect(self.sock)
            s.sendall((json.dumps({'op': op}) + '\n').encode())
            return json.loads(s.makefile().readline())

    def until(self, phase, secs=8):
        end = time.time() + secs
        seen = None
        while time.time() < end:
            try:
                st = self.ask('watch')
                seen = st['phase']
                if seen == phase:
                    return st
            except (OSError, ValueError):
                pass
            time.sleep(0.03)
        self.fail(f'never {phase}; last {seen}')

    def cli(self, *args):
        return subprocess.run([BIN, *args], env=self.env, capture_output=True, text=True, timeout=30)

    def calls(self):
        try:
            with open(f'{self.d}/calls') as f:
                return f.read().split('\n')[:-1]
        except OSError:
            return []

    def put(self, name, text=''):
        with open(f'{self.d}/{name}', 'w') as f:
            f.write(text)

    def test_what_you_say_starts_a_session_in_the_project_you_named(self):
        p = self.start()
        self.assertEqual(self.until('done')['project'], 'project-b')
        p.wait(8)
        self.assertEqual([(r['cwd'], r['prompt']) for r in self.launched], [(f'{self.d}/h/code/project-b', 'in project b, add a test')])
        # The stuck player held up neither the music's pause nor the prompt; it gets a second.
        self.assertEqual(sorted(self.calls()), ['pause', 'play', 'timeout 1'])

    def test_a_microphone_that_sends_nothing_is_an_error_and_the_music_plays_again(self):
        self.put('no-sound')
        p = self.start()
        self.assertIn('no sound comes from the microphone', self.until('error')['message'])
        p.wait(8)
        self.assertEqual(self.calls()[-1], 'play')
        self.assertEqual(self.launched, [])

    def test_killed_while_listening_the_music_plays_again(self):
        self.put('no-sound')
        p = self.start()
        self.until('listening')
        end = time.time() + 5
        while 'pause' not in self.calls() and time.time() < end:
            time.sleep(0.02)
        p.send_signal(signal.SIGTERM)
        p.wait(5)
        self.assertEqual(self.calls()[-1], 'play')
        self.assertFalse(os.path.exists(self.sock))

    def test_cancel_stops_the_speech_to_text_command(self):
        self.put('stt-takes', '30')
        p = self.start()
        self.until('transcribing')
        end = time.time() + 5
        while not os.path.exists(f'{self.d}/stt.pids') and time.time() < end:
            time.sleep(0.02)
        self.assertEqual(self.cli('voice', 'cancel').returncode, 0)
        p.wait(8)
        with open(f'{self.d}/stt.pids') as f:
            pid = int(f.read())
        self.assertFalse(os.path.exists(f'/proc/{pid}'), 'left running')
        self.assertEqual(self.launched, [])

    def test_too_late_to_cancel_says_so(self):
        self.launch_takes = 1
        p = self.start()
        self.until('starting')
        r = self.cli('voice', 'cancel')
        self.assertEqual(r.returncode, 1)
        self.assertIn('too late', r.stderr)
        p.wait(8)
        self.assertEqual(len(self.launched), 1)

    def test_the_panels_watch_clears_up_after_a_crash(self):
        with socket.socket(socket.AF_UNIX) as s:
            s.bind(self.sock)
        w = subprocess.Popen([BIN, 'voice', 'watch'], env=self.env, stdout=subprocess.DEVNULL)
        try:
            end = time.time() + 3
            while os.path.exists(self.sock) and time.time() < end:
                time.sleep(0.02)
            self.assertFalse(os.path.exists(self.sock))
        finally:
            w.kill()
            w.wait()


if __name__ == '__main__':
    unittest.main()
