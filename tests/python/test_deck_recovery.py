"""What the daemon does when it, or the deck's kitty, dies: with the real binary and a
stand-in for kitty, in a private home and runtime folder.

Run with:  python3 -m unittest discover -s tests/python   (needs `cargo build` first)
"""
import json
import os
import shutil
import signal
import socket
import struct
import subprocess
import tempfile
import time
import unittest

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..')
BIN = os.environ.get('CLAUDE_DECK_BIN') or os.path.join(ROOT, 'target', 'debug', 'claude-deck')

# A listener where kitty's would be, and canned answers for `kitty @`.
FAKE_KITTY = r'''#!/usr/bin/python3 -I
import fcntl, json, os, socket, sys
a = sys.argv[1:]
base = os.environ['FAKE_DIR']
def log(s):
    with open(base + '/kitty.calls', 'a') as f: f.write(s + '\n')
if a[:1] == ['--version']:
    print('kitty 0.47.1 created by test'); sys.exit(0)
if a[:1] == ['@']:
    to = a[a.index('--to') + 1][5:]; rest = a[a.index('--to') + 2:]
    s = socket.socket(socket.AF_UNIX)
    try: s.connect(to)
    except OSError as e: print('connect failed', e, file=sys.stderr); sys.exit(1)
    log('@ ' + ' '.join(rest))
    with open(base + '/win', 'a+') as f:
        fcntl.flock(f, fcntl.LOCK_EX); f.seek(0); n = int(f.read() or 100)
        if rest[0] == 'launch':
            n += 1; f.seek(0); f.truncate(); f.write(str(n)); print(n)
        elif rest[0] == 'ls':
            print(json.dumps([{'tabs': [{'windows': [{'id': i} for i in range(1, n + 1) if i != 50]}]}]))
        elif rest[:3] == ['kitten', 'deck.py', 'layout']: print('{}')
        else: print('ok')
    sys.exit(0)
s = socket.socket(socket.AF_UNIX); s.bind(a[a.index('--listen-on') + 1][5:]); s.listen(64)
log('START')
with open(base + '/kitty.pids', 'a') as f: f.write('%d\n' % os.getpid())
while True:
    c, _ = s.accept(); c.close()
'''


def alive(pid):
    try:
        with open(f'/proc/{pid}/stat') as f:
            return f.read().rsplit(')', 1)[1].split()[0] != 'Z'
    except OSError:
        return False


@unittest.skipUnless(os.path.exists(BIN) or os.environ.get('CI'), 'build the binary first')
class RecoveryTest(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix='cdre-', dir='/tmp')
        self.addCleanup(shutil.rmtree, self.d, True)
        env = {k: v for k, v in os.environ.items() if k in ('LANG', 'USER')}
        for k, v in (('HOME', 'h'), ('XDG_RUNTIME_DIR', 'r'), ('XDG_CONFIG_HOME', 'c'), ('XDG_STATE_HOME', 's'), ('XDG_DATA_HOME', 'd')):
            os.makedirs(f'{self.d}/{v}', mode=0o700)
            env[k] = f'{self.d}/{v}'
        os.makedirs(f'{self.d}/bin')
        with open(f'{self.d}/bin/kitty', 'w') as f:
            f.write(FAKE_KITTY)
        os.chmod(f'{self.d}/bin/kitty', 0o755)
        env['PATH'] = f'{self.d}/bin:/usr/bin:/bin'
        env['FAKE_DIR'] = self.d
        self.env = env
        os.makedirs(f'{self.d}/c/claude-deck')
        with open(f'{self.d}/c/claude-deck/config.json', 'w') as f:
            json.dump({'notify': False, 'sounds': False, 'notify_usage_reset': False, 'voice': {'keep_loaded': False}}, f)
        self.rt, self.st = f'{self.d}/r/claude-deck', f'{self.d}/s/claude-deck'
        self.procs = []
        self.addCleanup(self.stop_all)

    def stop_all(self):
        # Only what this test started: daemons on its own socket, its stand-in kittys.
        for pid in filter(None, [self.owner(), *(p.pid for p in self.procs if p.poll() is None), *self.kittys()]):
            try:
                with open(f'/proc/{pid}/environ', 'rb') as f:
                    ours = self.d.encode() in f.read()
                if ours:
                    os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
        for p in self.procs:
            p.wait(5)

    # ---- helpers

    def daemon(self, *args):
        with open(f'{self.d}/daemon.log', 'a') as log:
            p = subprocess.Popen([BIN, 'daemon', *args], env=self.env, stdin=subprocess.DEVNULL, stdout=log, stderr=log, cwd=self.d)
        self.procs.append(p)
        self.wait(lambda: self.owner() == p.pid, 'the daemon')
        return p

    def wait(self, cond, what, secs=10):
        end = time.time() + secs
        while time.time() < end:
            try:
                if cond():
                    return
            except (OSError, ValueError):
                pass
            time.sleep(0.03)
        self.fail(f'timed out waiting for {what}\n{self.read(f"{self.d}/daemon.log")}')

    def req(self, op, **kw):
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(20)
            s.connect(f'{self.rt}/daemon.sock')
            s.sendall((json.dumps({'op': op, **kw}) + '\n').encode())
            return json.loads(s.makefile().readline())

    def cli(self, *args):
        return subprocess.run([BIN, *args], env=self.env, capture_output=True, text=True, timeout=30, cwd=self.d, stdin=subprocess.DEVNULL)

    def owner(self, name='daemon.sock'):
        with socket.socket(socket.AF_UNIX) as s:
            try:
                s.connect(f'{self.rt}/{name}')
            except OSError:
                return None
            return struct.unpack('3i', s.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0]

    def read(self, path):
        try:
            with open(path) as f:
                return f.read()
        except OSError:
            return ''

    def kittys(self):
        return [int(x) for x in self.read(f'{self.d}/kitty.pids').split()]

    def deck(self, n=1):
        self.wait(lambda: len(self.kittys()) == n and self.owner('kitty.sock') == self.kittys()[-1], 'kitty')

    def session(self, sid, win):
        os.makedirs(f'{self.d}/h/{sid}', exist_ok=True)
        self.req('register', sid=sid, kitty_window=win, cwd=f'{self.d}/h/{sid}')
        self.hook(sid, 'SessionStart', win)

    def hook(self, sid, event, win, **kw):
        self.req('hook', sid=sid, kitty_window=win, payload=dict(hook_event_name=event, session_id=f'conv-{sid}', **kw))

    def state(self):
        return self.req('state')

    def saved(self):
        return [s['project'] for s in json.loads(self.read(f'{self.st}/workspace.json') or '[]')]

    def resumed(self):
        return [l.split('--resume ')[1].split()[0] for l in self.read(f'{self.d}/kitty.calls').splitlines() if '--resume' in l]

    # ---- the daemon dies

    def test_a_dead_daemon_is_replaced_without_a_second_deck(self):
        for sig in (signal.SIGKILL, signal.SIGTERM):
            with self.subTest(sig.name):
                n = len(self.kittys())
                p = self.daemon()
                self.deck(max(n, 1))
                kitty = self.kittys()[-1]
                self.session('a', 1)
                self.session('b', 2)
                self.hook('b', 'UserPromptSubmit', 2, prompt='x')
                self.session('gone', 50)      # its pane closes while no daemon runs
                p.send_signal(sig)
                p.wait(5)
                self.assertTrue(alive(kitty))
                r = self.cli('toggle')
                self.assertEqual(r.returncode, 0, r.stderr)
                self.wait(lambda: len(self.state()['sessions']) == 2, 'the sessions back')
                self.assertEqual(self.kittys(), [kitty], 'the same deck, no other')
                self.assertEqual({s['sid']: s['status'] for s in self.state()['sessions']}, {'a': 'your_turn', 'b': 'working'})
                self.assertTrue(self.state()['running'])
                os.kill(self.owner(), signal.SIGKILL)
                self.wait(lambda: self.owner() is None, 'the second daemon to go')

    def test_an_upgrade_loses_nothing_the_old_daemon_had(self):
        self.daemon()
        self.deck()
        self.session('a', 1)
        self.hook('a', 'UserPromptSubmit', 1, prompt='x')
        self.hook('a', 'Stop', 1, background_tasks=[])
        r = self.cli('upgrade')
        self.assertIn('upgraded; 1 sessions kept', r.stdout, r.stderr)
        self.assertEqual([(s['sid'], s['status'], s['seen']) for s in self.state()['sessions']], [('a', 'your_turn', False)])
        self.assertEqual(len(self.kittys()), 1)

    def test_upgrade_takes_over_a_deck_without_a_daemon(self):
        p = self.daemon()
        self.deck()
        self.session('a', 1)
        p.kill()
        p.wait(5)
        r = self.cli('upgrade')
        self.assertIn('took it over', r.stdout, r.stderr)
        self.assertEqual(len(self.state()['sessions']), 1)

    # ---- kitty dies

    def test_a_crashed_deck_can_be_restored_and_is_listed(self):
        self.daemon('--background')
        self.req('toggle')
        self.deck()
        self.session('first', 1)
        self.wait(lambda: self.saved() == ['first'], 'the first workspace saved')
        self.req('quit')
        self.wait(lambda: not self.state()['running'], 'the first deck to close')
        self.assertNotIn('unexpectedly', self.read(f'{self.d}/daemon.log'), 'you closed that one')
        self.req('toggle')
        self.deck(2)
        self.session('second', 1)
        self.wait(lambda: self.saved() == ['second'], 'the second workspace saved')
        os.kill(self.kittys()[-1], signal.SIGABRT)
        self.wait(lambda: not self.state()['running'], 'the crash to be noticed')
        self.assertIn('closed unexpectedly, with 1 sessions', self.read(f'{self.d}/daemon.log'))
        listed = self.cli('workspaces').stdout.splitlines()
        self.assertEqual([l.split()[-1] for l in listed], ['second', 'first'])
        # As they are listed, so they are restored.
        self.assertTrue(self.req('restore', index=1)['ok'])
        self.assertEqual(self.resumed(), ['conv-first'])

    def test_closing_it_in_kitty_is_no_crash(self):
        self.daemon()
        self.deck()
        self.session('a', 1)
        self.req('leaving', whole=True)
        os.kill(self.kittys()[-1], signal.SIGKILL)
        self.wait(lambda: not self.state()['running'], 'the deck to close')
        self.assertNotIn('unexpectedly', self.read(f'{self.d}/daemon.log'))
        self.assertEqual(self.saved(), ['a'], 'saved at once, not a moment later')

    # ---- restoring

    def test_restoring_twice_opens_each_conversation_once(self):
        self.daemon()
        self.deck()
        self.session('a', 1)
        self.session('b', 2)
        self.wait(lambda: len(self.saved()) == 2, 'the workspace saved')
        shutil.rmtree(f'{self.d}/h/b')         # its folder is gone meanwhile
        self.req('quit')
        self.wait(lambda: not self.state()['running'], 'the deck to close')
        r = self.req('restore')
        self.assertEqual((r['ok'], r['opened']), (True, 1))
        self.assertIn('/h/b', r['reason'])
        r = self.req('restore')
        self.assertFalse(r['ok'])
        self.assertEqual(self.resumed(), ['conv-a'])
        r = self.cli('restore', '7')
        self.assertEqual((r.returncode, 'no saved workspace' in r.stderr), (1, True))

    def test_a_session_resumed_after_its_exit_is_saved_again(self):
        self.daemon()
        self.deck()
        self.session('a', 1)
        self.wait(lambda: self.saved() == ['a'], 'a saved')
        self.hook('a', 'SessionEnd', 1)
        self.req('exited', sid='a', code=0)
        self.session('b', 2)
        self.wait(lambda: self.saved() == ['b'], 'only b saved')
        self.req('register', sid='a', kitty_window=1, cwd=f'{self.d}/h/a', resume='conv-a')
        self.wait(lambda: self.saved() == ['a', 'b'], 'a saved again')

    def test_a_logout_after_the_sessions_ended_keeps_the_workspace(self):
        p = self.daemon()
        self.deck()
        self.session('a', 1)
        self.wait(lambda: self.saved() == ['a'], 'a saved')
        self.hook('a', 'SessionEnd', 1)
        self.req('exited', sid='a', code=0)
        p.send_signal(signal.SIGTERM)
        p.wait(5)
        self.assertEqual(self.saved(), ['a'])

    def test_a_broken_history_is_put_aside(self):
        os.makedirs(self.st, exist_ok=True)
        with open(f'{self.st}/workspace-history.json', 'w') as f:
            f.write('[{"closed_at": 1, "sess')
        self.daemon('--background')
        self.assertIn('"sess', self.read(f'{self.st}/workspace-history.json.bad'))

    # ---- conversations

    def test_a_new_conversation_forgets_the_old_one(self):
        self.daemon()
        self.deck()
        self.session('a', 1)
        reg = dict(sid='a', kitty_window=1, cwd=f'{self.d}/h/a')
        self.assertEqual(self.req('exited', sid='a', code=0)['claude_session_id'], 'conv-a')
        self.req('register', **reg)
        self.assertEqual(self.req('exited', sid='a', code=0)['claude_session_id'], 'conv-a', 'the same one')
        self.req('register', **reg, fresh=True)
        self.assertIsNone(self.req('exited', sid='a', code=0)['claude_session_id'])
        self.req('register', **reg, resume='other')
        self.assertEqual(self.req('exited', sid='a', code=0)['claude_session_id'], 'other')

    def test_nothing_is_typed_into_a_claude_not_heard_from(self):
        self.daemon()
        self.deck()
        self.req('register', sid='a', kitty_window=1, cwd=self.d)
        self.assertIn('still starting', self.req('send', sid='a', text='hi')['error'])
        self.hook('a', 'SessionStart', 1)
        self.assertNotIn('still starting', str(self.req('send', sid='a', text='hi')))

    def test_actions_that_do_nothing_say_so(self):
        self.daemon()
        self.deck()
        for args in (['goto', '9'], ['next-waiting'], ['rail-focus']):
            r = self.cli(*args)
            self.assertEqual(r.returncode, 1, args)
            self.assertTrue(r.stderr.strip(), args)

    def test_the_panel_waits_out_a_restart(self):
        p = self.daemon()
        self.deck()
        rev = str(self.state()['rev'] + 10**9)
        watch = subprocess.Popen([BIN, 'watch', '--once', '--since', rev], env=self.env, stdout=subprocess.PIPE, text=True)
        self.procs.append(watch)
        time.sleep(0.3)
        p.kill()
        p.wait(5)
        self.daemon('--background')
        self.assertTrue(json.loads(watch.communicate(timeout=10)[0])['running'])


if __name__ == '__main__':
    unittest.main()
