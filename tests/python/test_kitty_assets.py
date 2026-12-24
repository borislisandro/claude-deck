"""Tests for the Python that claude-deck runs inside kitty (watcher, tab bar, kitten).

kitty's own modules aren't importable outside kitty, so small fakes stand in for
the boss, tabs and windows. Run with:  python3 -m unittest discover -s tests/python
"""
import importlib.util
import json
import os
import socket
import sys
import tempfile
import threading
import time
import types
import unittest

ASSETS = os.path.join(os.path.dirname(__file__), '..', '..', 'src', 'assets', 'kitty')

# ---- Stand-ins for kitty's modules ------------------------------------------------

_boss_holder = {'boss': None}


def _install_kitty_stubs():
    kitty = types.ModuleType('kitty')
    boss_mod = types.ModuleType('kitty.boss')
    boss_mod.get_boss = lambda: _boss_holder['boss']
    fdt = types.ModuleType('kitty.fast_data_types')
    fdt.timers = []
    fdt.focused_os_window = 0
    fdt.current_focused_os_window_id = lambda: fdt.focused_os_window
    fdt.add_timer = lambda fn, interval, repeat: fdt.timers.append((fn, interval, repeat))
    layout = types.ModuleType('kitty.layout')
    splits = types.ModuleType('kitty.layout.splits')

    class Pair:
        def __init__(self, horizontal=True):
            self.horizontal = horizontal
            self.one = self.two = None
            self.bias = 0.5

    splits.Pair = Pair
    kittens = types.ModuleType('kittens')
    tui = types.ModuleType('kittens.tui')
    handler = types.ModuleType('kittens.tui.handler')
    handler.result_handler = lambda **kw: (lambda fn: fn)
    for name, mod in {
        'kitty': kitty, 'kitty.boss': boss_mod, 'kitty.fast_data_types': fdt,
        'kitty.layout': layout, 'kitty.layout.splits': splits,
        'kittens': kittens, 'kittens.tui': tui, 'kittens.tui.handler': handler,
    }.items():
        sys.modules[name] = mod


_install_kitty_stubs()
RUNTIME = tempfile.mkdtemp(prefix='cdpy-', dir='/tmp')
os.environ['XDG_RUNTIME_DIR'] = RUNTIME
os.makedirs(os.path.join(RUNTIME, 'claude-deck'), exist_ok=True)


def load(name):
    spec = importlib.util.spec_from_file_location(f'deck_asset_{name}', os.path.join(ASSETS, f'{name}.py'))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


watcher = load('watcher')
tab_bar = load('tab_bar')
deck = load('deck')
title_bar = load('window_title_bar')


class Geo:
    def __init__(self, left, top, right, bottom):
        self.left, self.top, self.right, self.bottom = left, top, right, bottom


class Group:
    def __init__(self, wid):
        self.main_window_id = wid
        self.id = wid


class Layout:
    def __init__(self, name):
        self.name = name
        self.pairs_root = None


class Windows:
    def __init__(self, tab):
        self.tab = tab

    def iter_all_layoutable_groups(self):
        return [Group(w.id) for w in self.tab.wins]


class Window:
    def __init__(self, wid, geo=None, rail=False, columns=None):
        self.id = wid
        self.geometry = geo or Geo(0, 0, 100, 100)
        self.tab = None
        self.user_vars = {'deck_role': 'rail'} if rail else {}
        self.title = ''
        self.written = []
        if columns is not None:
            self.screen = types.SimpleNamespace(columns=columns)

    def tabref(self):
        return self.tab

    def write_to_child(self, data):
        self.written.append(data)


class Tab:
    def __init__(self, tid, wins, layout='splits'):
        self.id = tid
        self.wins = list(wins)
        for w in self.wins:
            w.tab = self
        self.windows = Windows(self)
        self.active_window = self.wins[0] if self.wins else None
        self.current_layout = Layout(layout)
        self.tm = None
        self.relayouts = 0

    def __iter__(self):
        return iter(self.wins)

    def tab_manager_ref(self):
        return self.tm

    def set_active_window(self, w):
        self.active_window = w

    def goto_layout(self, name):
        self.current_layout = Layout(name)

    def relayout(self):
        self.relayouts += 1

    def make_active(self):
        self.tm.active_tab = self

    def set_title(self, title):
        self.name = title or ''


class TabManager:
    def __init__(self, tabs, os_window_id=1):
        self.tabs = tabs
        for t in tabs:
            t.tm = self
        self.active_tab = tabs[0]
        self.os_window_id = os_window_id

    def __iter__(self):
        return iter(self.tabs)

    def set_active_tab(self, t):
        self.active_tab = t

    def mark_tab_bar_dirty(self):
        pass


class Boss:
    def __init__(self, *tms):
        self.all_tab_managers = list(tms)
        self.active_tab_manager = tms[0]
        self.moves, self.inserts, self.closed, self.confirms = [], [], [], []
        self._next_tab = 1000

    @property
    def all_tabs(self):
        return [t for tm in self.all_tab_managers for t in tm]

    @property
    def window_id_map(self):
        return {w.id: w for t in self.all_tabs for w in t.wins}

    @property
    def all_windows(self):
        return [w for t in self.all_tabs for w in t.wins]

    def tab_for_id(self, tid):
        return next((t for t in self.all_tabs if t.id == tid), None)

    def _move_window_to(self, window, target_tab_id, target_os_window_id=None):
        self.moves.append((window.id, target_tab_id))
        self.moved_into = target_os_window_id
        src = window.tab
        src.wins.remove(window)
        if target_tab_id == 'new':
            self._next_tab += 1
            dest = Tab(self._next_tab, [])
            src.tm.tabs.append(dest)
            dest.tm = src.tm
        else:
            dest = self.tab_for_id(target_tab_id)
        dest.wins.append(window)
        window.tab = dest

    def _insert_window_in_direction(self, w, dest, side):
        self.inserts.append((w.id, dest.id, side))

    def mark_window_for_close(self, w):
        self.closed.append(w.id)

    def confirm(self, msg, callback, *args, window=None, title=''):
        self.confirms.append((msg, callback, args, title))


def two_tabs():
    """Tab 10: windows 1 (left) and 2 (right). Tab 20: window 3."""
    t1 = Tab(10, [Window(1, Geo(0, 0, 50, 100)), Window(2, Geo(50, 0, 100, 100))])
    t2 = Tab(20, [Window(3)])
    boss = Boss(TabManager([t1, t2]))
    _boss_holder['boss'] = boss
    return boss, t1, t2


def kitten(boss, *args):
    return deck.handle_result(['deck.py', *[str(a) for a in args]], None, 0, boss)


# ---- deck.py: the kitten ------------------------------------------------------------

class KittenTest(unittest.TestCase):
    def test_peek_and_unpeek_restore_the_pane_you_were_in(self):
        boss, t1, t2 = two_tabs()
        self.assertEqual(kitten(boss, 'peek', 3), 'ok')
        self.assertIs(boss.active_tab_manager.active_tab, t2)
        # Peeking at another one keeps the original to go back to.
        self.assertEqual(kitten(boss, 'peek', 2), 'ok')
        self.assertIs(t1.active_window.id, 2)
        self.assertEqual(kitten(boss, 'unpeek'), 'ok')
        self.assertIs(boss.active_tab_manager.active_tab, t1)
        self.assertEqual(t1.active_window.id, 1)
        self.assertEqual(kitten(boss, 'peek', 99), 'missing')

    def test_focusing_a_rail_tells_it_the_keyboard_did(self):
        # The rail takes a focus nothing announced for a click at the pointer.
        rail = Window(9, rail=True)
        t = Tab(10, [Window(1), rail])
        boss = Boss(TabManager([t]))
        self.assertEqual(kitten(boss, 'focus', 9), 'ok')
        self.assertEqual(rail.written, [deck.RAIL_KEYBOARD_FOCUS])
        self.assertIs(t.active_window, rail)
        # Already focused: no focus change follows, so nothing to announce.
        kitten(boss, 'focus', 9)
        self.assertEqual(len(rail.written), 1)
        # A session pane is never sent it.
        kitten(boss, 'focus', 1)
        self.assertEqual(t.wins[0].written, [])

    def test_focus_ends_a_peek(self):
        boss, t1, t2 = two_tabs()
        kitten(boss, 'peek', 3)
        self.assertEqual(kitten(boss, 'focus', 3), 'ok')
        kitten(boss, 'unpeek')
        self.assertIs(boss.active_tab_manager.active_tab, t2, 'unpeek after a focus stays put')
        self.assertEqual(kitten(boss, 'focus', 99), 'missing')

    def test_place_into_its_own_tab(self):
        boss, t1, t2 = two_tabs()
        self.assertEqual(kitten(boss, 'place', 3, 'tab'), 'ok')
        self.assertEqual(boss.moves, [], 'already alone in its tab')
        self.assertEqual(kitten(boss, 'place', 2, 'tab'), 'ok')
        self.assertEqual(boss.moves, [(2, 'new')])

    def test_a_popped_out_pane_stays_in_its_window(self):
        boss, t1, t2 = two_tabs()
        t1.wins[1].os_window_id = 7
        kitten(boss, 'place', 2, 'tab')
        self.assertEqual(boss.moved_into, 7)

    def test_place_beside_another_pane(self):
        boss, t1, t2 = two_tabs()
        t2.current_layout = Layout('tall')
        self.assertEqual(kitten(boss, 'place', 1, 3, 'left'), 'ok')
        self.assertEqual(boss.inserts, [(1, 3, 'left')])
        self.assertEqual(t2.current_layout.name, 'splits', 'only splits can put a pane on a side')
        self.assertEqual(kitten(boss, 'place', 1, 3, 'diagonal'), 'missing')
        self.assertEqual(kitten(boss, 'place', 1, 1, 'left'), 'missing', 'not beside itself')
        self.assertEqual(kitten(boss, 'place', 1, 77, 'left'), 'missing')

    def test_panes_are_normalised_to_the_tab(self):
        boss, t1, t2 = two_tabs()
        tabs = json.loads(kitten(boss, 'panes'))
        self.assertEqual([t['tab'] for t in tabs], [10, 20])
        left, right = tabs[0]['panes']
        self.assertEqual((left['window'], left['x'], left['w'], left['h']), (1, 0, 0.5, 1))
        self.assertEqual((right['window'], right['x']), (2, 0.5))
        self.assertEqual(tabs[1]['panes'], [{'window': 3, 'x': 0, 'y': 0, 'w': 1, 'h': 1}])

    def test_panes_carry_the_tabs_shape_and_split_tree(self):
        boss, t1, t2 = two_tabs()
        Pair = sys.modules['kitty.layout.splits'].Pair
        root = Pair(horizontal=True)
        root.one, root.two, root.bias = 1, Pair(horizontal=False), 0.3
        root.two.one, root.two.two = 2, 99  # 99: a group with no window any more
        t1.current_layout.pairs_root = root
        tab = json.loads(kitten(boss, 'panes'))[0]
        self.assertEqual(tab['tree'], {'h': True, 'bias': 0.3, 'one': 1, 'two': 2})
        self.assertGreater(tab['aspect'], 0)
        self.assertNotIn('tree', json.loads(kitten(boss, 'panes'))[1], 'one pane, no splits')

    def test_zoomed_tab_panes_become_columns(self):
        boss, t1, t2 = two_tabs()
        t1.current_layout = Layout('stack')
        for w in t1.wins:
            w.geometry = Geo(0, 0, 100, 100)
        panes = json.loads(kitten(boss, 'panes'))[0]['panes']
        self.assertEqual([(p['x'], p['w']) for p in panes], [(0, 0.5), (0.5, 0.5)])

    def test_rename_names_a_tab_by_its_id_or_a_pane_in_it(self):
        boss, t1, t2 = two_tabs()
        self.assertEqual(kitten(boss, 'rename', 'tab', t1.id, json.dumps('-- C:\\new "é"')), 'ok')
        self.assertEqual(t1.name, '-- C:\\new "é"')
        self.assertEqual(kitten(boss, 'rename', 'window', t2.wins[0].id, json.dumps('Games')), 'ok')
        self.assertEqual(t2.name, 'Games')
        self.assertEqual(kitten(boss, 'rename', 'tab', t1.id, json.dumps('')), 'ok')
        self.assertEqual(t1.name, '', 'back to its own')
        self.assertEqual(kitten(boss, 'rename', 'tab', 999, json.dumps('x')), 'missing')
        self.assertEqual(kitten(boss, 'rename', 'window', 999, json.dumps('x')), 'missing')

    def test_untile_one_tab(self):
        boss, t1, t2 = two_tabs()
        self.assertEqual(kitten(boss, 'untile-tab', 10), 'ok')
        self.assertEqual(boss.moves, [(2, 'new')], 'the first pane keeps the tab')
        self.assertEqual(kitten(boss, 'untile-tab', 999), 'missing')

    def test_untile_everything_keeps_each_tabs_active_pane(self):
        boss, t1, t2 = two_tabs()
        t1.active_window = t1.wins[1]
        kitten(boss, 'untile', 1, 2, 3)
        self.assertEqual(boss.moves, [(1, 'new')])

    def test_tile_gathers_and_evens_out(self):
        boss, t1, t2 = two_tabs()
        self.assertEqual(kitten(boss, 'tile', 1, 2, 3), 'ok')
        self.assertEqual(boss.moves, [(3, 10)])
        self.assertEqual(t1.current_layout.name, 'splits')
        self.assertIsNotNone(t1.current_layout.pairs_root)

    def test_even_splits_gives_every_pane_the_same_share(self):
        tab = Tab(1, [Window(i) for i in range(1, 6)])
        deck._even_splits(tab)
        root = tab.current_layout.pairs_root
        # 5 panes: 3 columns of 2, 2 and 1.
        self.assertTrue(root.horizontal)
        self.assertAlmostEqual(root.bias, 1 / 3)
        first_col = root.one
        self.assertFalse(first_col.horizontal)
        self.assertEqual((first_col.one, first_col.two), (1, 2))
        self.assertAlmostEqual(root.two.bias, 1 / 2)
        self.assertEqual(root.two.two, 5)
        self.assertEqual(tab.relayouts, 1)
        single = Tab(2, [Window(9)])
        deck._even_splits(single)
        self.assertIsNone(single.current_layout.pairs_root)

    def test_close_now_or_after_asking(self):
        boss, t1, t2 = two_tabs()
        self.assertEqual(kitten(boss, 'close', 1, 'idle'), 'ok')
        self.assertEqual(boss.closed, [1])
        kitten(boss, 'close', 2, 'working', '#2 api')
        msg, cb, args, title = boss.confirms[-1]
        self.assertIn('still working in session #2 api', msg)
        self.assertEqual(title, 'Close session')
        cb(False, *args)
        self.assertEqual(boss.closed, [1], 'Esc keeps it')
        cb(True, *args)
        self.assertEqual(boss.closed, [1, 2])
        kitten(boss, 'close', 1, 'waiting', '#1 api')
        self.assertIn('waiting for your answer in session #1 api', boss.confirms[-1][0])
        # In another workspace: the question is shown, not left where nobody looks.
        self.assertIs(boss.active_tab_manager.active_tab, t1)
        kitten(boss, 'close', 3, 'ask')
        self.assertIs(boss.active_tab_manager.active_tab, t2)
        self.assertTrue(boss.confirms[-1][0].startswith('Close this pane?'))
        self.assertEqual(kitten(boss, 'close', 42, 'idle'), 'missing')

    def test_layout_maps_windows_to_tabs(self):
        boss, t1, t2 = two_tabs()
        out = json.loads(kitten(boss, 'layout'))['windows']
        self.assertEqual(out['1']['tab'], 10)
        self.assertEqual(out['3'], {'tab': 20, 'os_window': 1, 'layout': 'splits'})

    def test_unknown_command(self):
        boss, _, _ = two_tabs()
        self.assertEqual(kitten(boss, 'dance'), 'unknown')
        self.assertEqual(deck.handle_result(['deck.py'], None, 0, boss), 'unknown')


# ---- deck.py: the rail -------------------------------------------------------------

def Pair(h=True, one=None, two=None, bias=0.5):
    p = sys.modules['kitty.layout.splits'].Pair(horizontal=h)
    p.one, p.two, p.bias = one, two, bias
    return p


def tree(node):
    P = sys.modules['kitty.layout.splits'].Pair
    if isinstance(node, P):
        return {'h': node.horizontal, 'one': tree(node.one), 'two': tree(node.two)}
    return node


def railed_tab(tid=10, rail_cols=28):
    """A tab with its rail (9) pinned left of panes 1 and 2."""
    rail = Window(9, Geo(0, 0, 280, 100), rail=True, columns=rail_cols)
    a = Window(1, Geo(280, 0, 640, 100), columns=36)
    b = Window(2, Geo(640, 0, 1000, 100), columns=36)
    t = Tab(tid, [rail, a, b])
    t.current_layout.pairs_root = Pair(True, 9, Pair(True, 1, 2), 0.28)
    return t


class RailTest(unittest.TestCase):
    def launcher(self, launched):
        def launch(tab):
            w = Window(800 + len(launched), Geo(0, 0, 10, 100), rail=True, columns=4)
            w.tab = tab
            tab.wins.append(w)
            launched.append(tab.id)
            return w
        return launch

    def test_every_tab_with_panes_gets_one_rail_pinned_left(self):
        t1 = Tab(10, [Window(1, Geo(0, 0, 500, 100), columns=50), Window(2, Geo(500, 0, 1000, 100), columns=50)])
        t1.current_layout.pairs_root = Pair(True, 1, 2)
        boss = Boss(TabManager([t1]))
        launched = []
        done = deck.reconcile_rails(boss, True, 28, self.launcher(launched))
        self.assertEqual(launched, [10])
        self.assertIn(('pin', 10), done)
        root = t1.current_layout.pairs_root
        self.assertEqual(tree(root), {'h': True, 'one': 800, 'two': {'h': True, 'one': 1, 'two': 2}})
        # 28 columns of 10 px in a 1000 px tab.
        self.assertAlmostEqual(root.bias, 0.28)

    def test_a_rail_already_in_place_is_left_alone(self):
        t = railed_tab()
        boss = Boss(TabManager([t]))
        self.assertEqual(deck.reconcile_rails(boss, True, 28, self.launcher([])), [])
        self.assertEqual(t.relayouts, 0)

    def test_a_rail_that_drifted_is_put_back(self):
        # Somewhere inside the tree (a split opened beside it), and too narrow.
        t = railed_tab(rail_cols=16)
        t.current_layout.pairs_root = Pair(True, Pair(False, 9, 3), Pair(True, 1, 2))
        t.wins.append(Window(3))
        t.wins[-1].tab = t
        boss = Boss(TabManager([t]))
        deck.reconcile_rails(boss, True, 28, self.launcher([]))
        root = t.current_layout.pairs_root
        self.assertEqual(tree(root), {'h': True, 'one': 9, 'two': {'h': True, 'one': 3, 'two': {'h': True, 'one': 1, 'two': 2}}})
        # Pinned; its width (16 columns, 28 wanted) is corrected on the next pass.
        before = root.bias
        self.assertEqual(deck.reconcile_rails(boss, True, 28, self.launcher([])), [('pin', 10)])
        self.assertAlmostEqual(root.bias, min(0.6, before * 28 / 16))
        # Within a column of the width wanted: left alone (kitty rounds).
        t.wins[0].screen.columns = 27
        self.assertEqual(deck.reconcile_rails(boss, True, 28, self.launcher([])), [])

    def test_a_tab_left_with_its_rail_alone_closes(self):
        rail = Window(9, rail=True)
        t = Tab(10, [rail])
        boss = Boss(TabManager([t, Tab(20, [Window(3)])]))
        boss.all_tab_managers[0].tabs[1].current_layout = Layout('stack')
        done = deck.reconcile_rails(boss, True, 28, self.launcher([]))
        self.assertEqual(done, [('close', 9)], 'and no rail is opened in a zoomed tab')
        self.assertEqual(boss.closed, [9])

    def test_extra_rails_close_and_turning_rails_off_closes_them_all(self):
        t = railed_tab()
        extra = Window(8, rail=True)
        extra.tab = t
        t.wins.append(extra)
        boss = Boss(TabManager([t]))
        deck.reconcile_rails(boss, True, 28, self.launcher([]))
        self.assertEqual(boss.closed, [8])
        boss.closed.clear()
        deck.reconcile_rails(boss, False, 28, self.launcher([]))
        self.assertEqual(sorted(boss.closed), [8, 9])

    def test_the_close_dialog_tab_gets_no_rail(self):
        w = Window(5)
        w.user_vars = {'deck_dialog': '1'}
        boss = Boss(TabManager([Tab(10, [w])]))
        self.assertEqual(deck.reconcile_rails(boss, True, 28, self.launcher([])), [])

    def test_a_pane_named_twice_in_the_tree_is_put_right(self):
        # {rail | {{3 | 63} | 3}}: pane 3 laid out twice, an empty hole where one copy goes.
        t = Tab(10, [Window(3), Window(63), Window(9, rail=True)])
        t.current_layout = Layout('splits')
        t.current_layout.pairs_root = Pair(True, 9, Pair(True, Pair(True, 3, 63), 3, 0.013), 0.25)
        boss = Boss(TabManager([t]))
        done = deck.reconcile_rails(boss, True, 28, lambda tab: None)
        self.assertIn(('heal', 10), done)
        root = t.current_layout.pairs_root
        self.assertEqual(deck._leaves(root), [9, 3, 63], 'each pane once, the first copy kept')
        self.assertEqual((root.one, root.bias), (9, 0.25), 'the rail and its width untouched')
        # A pane that's gone: out, its sibling takes the room.
        t.current_layout.pairs_root = Pair(True, 9, Pair(False, 3, Pair(True, 63, 77)))
        self.assertTrue(deck.heal_tree(t))
        self.assertEqual(deck._leaves(t.current_layout.pairs_root), [9, 3, 63])
        self.assertFalse(deck.heal_tree(t), 'a sound tree is left alone')

    def test_trees_and_panes_look_past_the_rail(self):
        t = railed_tab()
        boss = Boss(TabManager([t]))
        out = json.loads(kitten(boss, 'layout'))
        self.assertEqual(sorted(out['windows']), ['1', '2'])
        self.assertEqual(out['trees']['10'], {'h': True, 'bias': 0.5, 'one': 1, 'two': 2})
        tab = json.loads(kitten(boss, 'panes'))[0]
        self.assertEqual([p['window'] for p in tab['panes']], [1, 2])
        self.assertEqual(tab['panes'][0]['x'], 0, 'positions are within the sessions, not the rail')
        self.assertEqual(tab['tree'], {'h': True, 'bias': 0.5, 'one': 1, 'two': 2})

    def test_arrange_keeps_the_rail(self):
        t = railed_tab()
        boss = Boss(TabManager([t]))
        saved = {'h': False, 'bias': 0.3, 'one': 2, 'two': 1}
        self.assertEqual(kitten(boss, 'arrange', json.dumps(saved)), 'ok')
        root = t.current_layout.pairs_root
        self.assertEqual(tree(root), {'h': True, 'one': 9, 'two': {'h': False, 'one': 2, 'two': 1}})

    def test_tiling_keeps_the_rail_out_of_the_grid(self):
        t = railed_tab()
        t.wins.append(Window(3))
        t.wins[-1].tab = t
        tab = deck._even_splits(t)
        root = t.current_layout.pairs_root
        self.assertEqual(root.one, 9)
        leaves = []

        def walk(n):
            if isinstance(n, sys.modules['kitty.layout.splits'].Pair):
                walk(n.one), walk(n.two)
            else:
                leaves.append(n)
        walk(root.two)
        self.assertEqual(sorted(leaves), [1, 2, 3])
        self.assertIsNone(tab)

    def test_session_commands_leave_the_rail_alone(self):
        t = railed_tab()
        boss = Boss(TabManager([t]))
        _boss_holder['boss'] = boss
        self.assertEqual(kitten(boss, 'close', 9, 'idle'), 'rail')
        self.assertEqual(kitten(boss, 'place', 9, 'tab'), 'missing')
        self.assertEqual(kitten(boss, 'place', 1, 9, 'left'), 'missing', 'nothing goes beside the rail')
        # Its tab holds two sessions: moving one out is allowed, the last one isn't.
        self.assertEqual(kitten(boss, 'place', 1, 'tab'), 'ok')
        self.assertEqual(boss.moves, [(1, 'new')])
        self.assertEqual(kitten(boss, 'place', 2, 'tab'), 'ok')
        self.assertEqual(boss.moves, [(1, 'new')], 'alone with its rail already')
        # Untiling keeps a session, never the rail, even with the rail focused.
        t2 = railed_tab(30)
        t2.active_window = t2.wins[0]
        boss2 = Boss(TabManager([t2]))
        kitten(boss2, 'untile', 1, 2)
        self.assertEqual(boss2.moves, [(2, 'new')])
        boss3 = Boss(TabManager([railed_tab(40)]))
        kitten(boss3, 'untile-tab', 40)
        self.assertEqual(boss3.moves, [(2, 'new')])

    def four_panes(self):
        rail = Window(9, Geo(0, 0, 100, 400), rail=True, columns=10)
        wins = [Window(1, Geo(100, 0, 300, 200)), Window(2, Geo(300, 0, 500, 200)),
                Window(3, Geo(100, 200, 300, 400)), Window(4, Geo(300, 200, 500, 400))]
        t = Tab(10, [rail] + wins)
        t.current_layout.pairs_root = Pair(True, 9, Pair(True, 1, 2))
        return t

    def test_presets_lay_out_the_sessions_beside_the_rail(self):
        t = self.four_panes()
        boss = Boss(TabManager([t]))
        self.assertEqual(kitten(boss, 'preset', 'columns'), 'columns')
        root = t.current_layout.pairs_root
        self.assertEqual(root.one, 9)
        self.assertEqual(tree(root.two), {'h': True, 'one': 1, 'two': {'h': True, 'one': 2, 'two': {'h': True, 'one': 3, 'two': 4}}})
        self.assertAlmostEqual(root.two.bias, 1 / 4)
        kitten(boss, 'preset', 'rows')
        self.assertFalse(t.current_layout.pairs_root.two.horizontal)
        kitten(boss, 'preset', 'grid')
        two = t.current_layout.pairs_root.two
        self.assertEqual(tree(two), {'h': True, 'one': {'h': False, 'one': 1, 'two': 2}, 'two': {'h': False, 'one': 3, 'two': 4}})
        # main: the active session on the left, the others stacked beside it.
        t.active_window = t.wins[3]
        kitten(boss, 'preset', 'main')
        two = t.current_layout.pairs_root.two
        self.assertEqual(two.one, 3)
        self.assertAlmostEqual(two.bias, 0.6)
        self.assertEqual(kitten(boss, 'preset', 'spiral'), 'error: spiral')
        self.assertEqual(kitten(boss, 'preset', 'grid', 77), 'missing')

    def test_next_cycles_through_the_presets(self):
        t = self.four_panes()
        boss = Boss(TabManager([t]))
        got = [kitten(boss, 'preset', 'next') for _ in range(5)]
        self.assertEqual(got, ['columns', 'rows', 'grid', 'main', 'columns'])

    def test_one_session_has_nothing_to_lay_out(self):
        t = railed_tab()
        t.wins.remove(t.wins[2])
        before = t.current_layout.pairs_root
        boss = Boss(TabManager([t]))
        self.assertEqual(kitten(boss, 'preset', 'grid'), 'grid')

    def test_equalize_shares_by_panes_and_leaves_the_rail(self):
        t = self.four_panes()
        root = Pair(True, 9, Pair(True, 1, Pair(True, Pair(False, 2, 3, 0.9), 4, 0.1), 0.8), 0.15)
        t.current_layout.pairs_root = root
        boss = Boss(TabManager([t]))
        self.assertEqual(kitten(boss, 'equalize'), 'ok')
        self.assertAlmostEqual(root.bias, 0.15, msg='the rail keeps its width')
        self.assertAlmostEqual(root.two.bias, 1 / 3, msg='three columns: 1 | (2/3) | 4')
        self.assertAlmostEqual(root.two.two.bias, 1 / 2)
        self.assertAlmostEqual(root.two.two.one.bias, 1 / 2)
        t.current_layout = Layout('stack')
        self.assertEqual(kitten(boss, 'equalize'), 'not splits')

    def test_caps_report_what_this_kitty_has(self):
        boss, _, _ = two_tabs()
        caps = json.loads(kitten(boss, 'caps'))
        self.assertTrue(caps['splits_tree'])
        self.assertTrue(caps['move_window'])
        self.assertTrue(caps['insert_window'])


# ---- watcher.py: focus, close and order reports -----------------------------------

class Listener:
    """A stand-in daemon socket collecting what the watcher sends."""

    def __init__(self, path):
        self.path = path
        self.lines = []
        if os.path.exists(path):
            os.unlink(path)
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.bind(path)
        self.sock.listen(8)
        self.sock.settimeout(0.05)
        self.stop = False
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    def _run(self):
        while not self.stop:
            try:
                conn, _ = self.sock.accept()
            except OSError:
                continue
            with conn:
                data = b''
                while chunk := conn.recv(4096):
                    data += chunk
                self.lines += [json.loads(line) for line in data.decode().splitlines() if line]

    def wait(self, n):
        deadline = time.time() + 3
        while len(self.lines) < n and time.time() < deadline:
            time.sleep(0.01)
        return self.lines

    def close(self):
        self.stop = True
        self.thread.join()
        self.sock.close()
        os.unlink(self.path)


class WatcherTest(unittest.TestCase):
    def setUp(self):
        watcher._last_order['ids'] = None
        self.daemon = Listener(watcher._SOCK)

    def tearDown(self):
        self.daemon.close()

    def test_focus_and_close_messages_match_the_daemon_protocol(self):
        # src/proto.rs has the matching test for the Rust side.
        boss, t1, _ = two_tabs()
        FocusTest.keyboard_on(boss, t1.wins[0])
        watcher._send_focus(boss)
        FocusTest.keyboard_on(boss, None)
        watcher._send_focus(boss)
        watcher.on_close(boss, t1.wins[1], {})
        got = self.daemon.wait(3)
        self.assertIn({'op': 'focus', 'kitty_window': 1, 'focused': True}, got)
        self.assertIn({'op': 'focus', 'kitty_window': 1, 'focused': False}, got)
        self.assertIn({'op': 'closed', 'kitty_window': 2}, got)

    def test_order_is_tabs_then_reading_order_and_only_sent_on_change(self):
        top_right = Window(5, Geo(50, 0, 100, 50))
        top_left = Window(6, Geo(0, 3, 50, 50))     # a few pixels lower: still the same row
        bottom = Window(7, Geo(0, 50, 100, 100))
        t1 = Tab(1, [bottom, top_right, top_left])
        t2 = Tab(2, [Window(4)])
        boss = Boss(TabManager([t1, t2]))
        self.assertEqual(watcher._order(boss), [6, 5, 7, 4])
        watcher.on_tab_bar_dirty(boss, None, {})
        watcher.on_tab_bar_dirty(boss, None, {})
        self.assertEqual(self.daemon.wait(1), [{'op': 'order', 'windows': [6, 5, 7, 4], 'tabs': [
            {'id': 1, 'windows': [6, 5, 7], 'rails': []},
            {'id': 2, 'windows': [4], 'rails': []},
        ], 'titles': {'4': '', '5': '', '6': '', '7': ''}}])
        time.sleep(0.1)
        self.assertEqual(len(self.daemon.lines), 1, 'unchanged order is not resent')
        # A new topic is news; the spinner turning in front of it is not.
        top_left.title = '✳ Fix the login'
        watcher.on_tab_bar_dirty(boss, None, {})
        top_left.title = '✻ Fix the login'
        watcher.on_tab_bar_dirty(boss, None, {})
        got = self.daemon.wait(2)
        self.assertEqual(len(got), 2)
        self.assertEqual(got[1]['titles']['6'], 'Fix the login')
        time.sleep(0.1)
        self.assertEqual(len(self.daemon.lines), 2)
        # So is a workspace's name.
        t2.name = 'Games'
        watcher.on_tab_bar_dirty(boss, None, {})
        self.assertEqual(self.daemon.wait(3)[2]['tabs'][1], {'id': 2, 'windows': [4], 'rails': [], 'name': 'Games'})

    def test_an_order_the_daemon_missed_is_sent_again(self):
        boss, _, _ = two_tabs()
        self.daemon.close()
        watcher.on_tab_bar_dirty(boss, None, {})      # nobody listening: lost
        self.daemon = Listener(watcher._SOCK)
        watcher.on_tab_bar_dirty(boss, None, {})
        self.assertEqual(len(self.daemon.wait(1)), 1, 'a failed send is retried')
        watcher._send_order(boss, force=True)          # the periodic resend
        self.assertEqual(len(self.daemon.wait(2)), 2)

    def test_topic_drops_the_spinner(self):
        self.assertEqual(watcher.topic('✳ Fix the login'), 'Fix the login')
        self.assertEqual(watcher.topic('◐  deck-shell'), 'deck-shell')
        self.assertEqual(watcher.topic('~/src/api'), '~/src/api')
        self.assertEqual(watcher.topic(''), '')

    def test_tick_redraws_and_registers_once(self):
        boss, _, _ = two_tabs()
        from kitty import fast_data_types
        fast_data_types.timers.clear()
        watcher._timer['started'] = False
        watcher.on_load(boss, {})
        watcher.on_load(boss, {})
        self.assertEqual(len(fast_data_types.timers), 1)
        watcher._tick(None)
        self.assertTrue(self.daemon.wait(1))


class WatcherRailTest(unittest.TestCase):
    def setUp(self):
        watcher._rail_cfg['cfg'] = None
        watcher._rail_launches.clear()

    def tearDown(self):
        if os.path.exists(watcher._STATE):
            os.unlink(watcher._STATE)

    def test_rails_are_not_panes(self):
        t = railed_tab()
        boss = Boss(TabManager([t]))
        self.assertEqual(watcher._order(boss), [1, 2])
        self.assertEqual(watcher._tabs(boss), [{'id': 10, 'windows': [1, 2], 'rails': [9]}])

    def test_rail_settings_come_from_the_daemons_state(self):
        with open(watcher._STATE, 'w') as f:
            json.dump({'rail': {'enabled': True, 'width': 3}}, f)
        self.assertEqual(watcher._read_rail_cfg(), {'enabled': True, 'width': 8}, 'never narrower than 8')
        with open(watcher._STATE, 'w') as f:
            json.dump({'windows': {}}, f)
        self.assertIsNone(watcher._read_rail_cfg(), 'an older daemon: rails left as they are')
        with open(watcher._STATE, 'w') as f:
            f.write('{broken')
        self.assertIsNone(watcher._read_rail_cfg())

    def test_no_settings_no_rails_touched(self):
        rail = Window(9, rail=True)
        boss = Boss(TabManager([Tab(10, [rail])]))
        watcher._keep_rails(boss)
        self.assertEqual(boss.closed, [])

    def test_the_watcher_uses_the_kitten_beside_it(self):
        self.assertTrue(hasattr(watcher._deck(), 'reconcile_rails'))

    def test_a_new_workspace_gets_its_rail_as_soon_as_kitty_is_done(self):
        # A session dragged to a workspace of its own: kitty marks the tab bar dirty as the
        # tab appears, in the middle of moving the pane. The rail goes in right after (a
        # timer of no delay), never during: kitty would add the pane to the tree twice.
        from kitty import fast_data_types
        fast_data_types.timers.clear()
        watcher._soon['queued'] = False
        railed = railed_tab()
        new = Tab(11, [Window(5)])
        new.current_layout = Layout('splits')
        boss = Boss(TabManager([railed, new]))
        launched = []
        watcher._rail_cfg['cfg'] = {'enabled': True, 'width': 28}
        real = watcher._launch_rail
        watcher._launch_rail = lambda b, tab: launched.append(tab.id)
        try:
            watcher.on_tab_bar_dirty(boss, None, {})
            watcher.on_tab_bar_dirty(boss, None, {})
            self.assertEqual(launched, [], 'not in the middle of what kitty is doing')
            self.assertEqual([(i, r) for _, i, r in fast_data_types.timers], [(0, False)], 'once, at once')
            fast_data_types.timers.pop()[0](1)
            self.assertEqual(launched, [11])
            # Nothing missing: kitty's other tab bar events don't touch the rails.
            launched.clear()
            self.assertFalse(watcher._missing_rail(Boss(TabManager([railed_tab()]))))
            watcher._rail_cfg['cfg'] = {'enabled': False, 'width': 28}
            self.assertFalse(watcher._missing_rail(boss), 'rails off')
        finally:
            watcher._launch_rail = real
            fast_data_types.timers.clear()

    def test_a_rail_opened_in_a_background_tab_leaves_its_pane_active(self):
        boss, t1, t2 = two_tabs()
        launch_mod = types.ModuleType('kitty.launch')
        launch_mod.parse_launch_args = lambda args: types.SimpleNamespace(opts=args, args=[])

        def launch(boss, opts, args, target_tab=None):
            # As kitty does: --keep-focus is about the tab on screen, not this one.
            rail = Window(9, rail=True)
            rail.tab = target_tab
            target_tab.wins.append(rail)
            target_tab.active_window = rail
            return rail

        launch_mod.launch = launch
        real = sys.modules.get('kitty.launch')
        sys.modules['kitty.launch'] = launch_mod
        try:
            self.assertEqual(watcher._launch_rail(boss, t2).id, 9)
        finally:
            sys.modules.pop('kitty.launch')
            if real is not None:
                sys.modules['kitty.launch'] = real
        self.assertEqual(t2.active_window.id, 3)

    def test_what_lies_over_a_pane_is_no_pane(self):
        boss, t1, _ = two_tabs()
        overlay = Window(50, Geo(0, 0, 50, 100))
        overlay.tab = t1
        t1.wins.append(overlay)
        t1.windows.iter_all_layoutable_groups = lambda: [Group(1), Group(2)]
        self.assertEqual(watcher._tabs(boss)[0]['windows'], [1, 2])

    def test_zooming_keeps_the_order(self):
        a, b, c = Window(1, Geo(50, 0, 100, 100)), Window(2, Geo(0, 50, 50, 100)), Window(3, Geo(0, 0, 50, 50))
        t = Tab(10, [a, b, c])
        boss = Boss(TabManager([t]))
        self.assertEqual(watcher._order(boss), [3, 1, 2])
        t.current_layout = Layout('stack')
        for w in t.wins:
            w.geometry = Geo(0, 0, 100, 100)
        self.assertEqual(watcher._order(boss), [3, 1, 2])

    def test_a_new_daemon_is_told_at_once(self):
        a = Listener(watcher._SOCK)
        watcher._new_daemon()
        self.assertFalse(watcher._new_daemon())
        a.close()
        if os.path.exists(watcher._SOCK):
            os.unlink(watcher._SOCK)
        self.assertFalse(watcher._new_daemon(), 'nobody there')
        b = Listener(watcher._SOCK)
        self.addCleanup(b.close)
        self.assertTrue(watcher._new_daemon())
        self.assertFalse(watcher._new_daemon())

    def test_the_picker_is_told_from_a_shell(self):
        boss, _, t2 = two_tabs()
        self.assertNotIn('pickers', watcher._tabs(boss)[1])
        t2.wins[0].user_vars = {'deck_pick': '1'}
        self.assertEqual(watcher._tabs(boss)[1]['pickers'], [3])

    def test_a_rail_that_keeps_dying_is_not_relaunched_forever(self):
        now = 1000.0
        for i in range(watcher.RAIL_TRIES):
            self.assertTrue(watcher._rail_allowed(10, now + i))
            watcher._rail_launches[10].append(now + i)
        self.assertFalse(watcher._rail_allowed(10, now + 5))
        self.assertTrue(watcher._rail_allowed(20, now + 5), 'other tabs are not held back')
        self.assertTrue(watcher._rail_allowed(10, now + watcher.RAIL_WINDOW + 10), 'and it tries again later')


class FocusTest(unittest.TestCase):
    """What the daemon is told about where you are."""

    def setUp(self):
        self.fdt = sys.modules['kitty.fast_data_types']
        self.fdt.timers.clear()
        watcher._focus.update(win=None, queued=False)
        self.sent = []
        self.real_send, watcher._send = watcher._send, lambda msg: self.sent.append(msg) or True
        self.boss, self.t1, self.t2 = two_tabs()

    def tearDown(self):
        watcher._send = self.real_send
        watcher._focus.update(win=None, queued=False)
        self.fdt.focused_os_window = 0
        self.fdt.timers.clear()

    @staticmethod
    def keyboard_on(boss, window):
        """`window` is its OS window's active one, which has the keyboard (None: another app)."""
        fdt = sys.modules['kitty.fast_data_types']
        fdt.focused_os_window = 1 if window else 0
        boss.os_window_map = {1: types.SimpleNamespace(active_window=window)}

    def run_timers(self):
        timers, self.fdt.timers[:] = list(self.fdt.timers), []
        for fn, _, _ in timers:
            fn(0)

    def test_a_pane_becoming_active_in_a_minimized_deck_is_not_you_looking(self):
        self.keyboard_on(self.boss, None)
        # kitty says "focused" whenever a pane becomes its tab's active one.
        watcher.on_focus_change(self.boss, self.t1.wins[0], {'focused': True})
        self.run_timers()
        self.assertEqual(self.sent, [])

    def test_a_focus_kitty_kept_quiet_about_is_noticed_at_the_next_tick(self):
        self.keyboard_on(self.boss, self.t1.wins[1])
        watcher._send_focus(self.boss)
        self.assertEqual(self.sent, [{'op': 'focus', 'kitty_window': 2, 'focused': True}])
        watcher._send_focus(self.boss)
        self.assertEqual(len(self.sent), 1, 'said once')
        watcher._send_focus(self.boss, again=True)
        self.assertEqual(len(self.sent), 2, 'and again now and then, for a new daemon')

    def test_a_burst_of_changes_is_looked_at_once_it_settled(self):
        self.keyboard_on(self.boss, self.t1.wins[0])
        for w in self.t1.wins:
            watcher.on_focus_change(self.boss, w, {'focused': True})
        self.assertEqual(self.sent, [], 'not in the middle of it')
        self.keyboard_on(self.boss, self.t1.wins[1])
        self.run_timers()
        self.assertEqual(self.sent, [{'op': 'focus', 'kitty_window': 2, 'focused': True}])


class WatcherWithoutDaemonTest(unittest.TestCase):
    def test_a_missing_daemon_is_not_an_error(self):
        boss, t1, _ = two_tabs()
        watcher.on_focus_change(boss, t1.wins[0], {'focused': True})
        watcher.on_close(boss, t1.wins[0], {})


# ---- watcher.py: asking before the deck closes -------------------------------------

class CloseBoss(Boss):
    """A boss with the parts of kitty's close machinery the watcher hooks."""

    def __init__(self, *tms):
        super().__init__(*tms)
        self.os_window_map = {tm.os_window_id: tm for tm in tms}
        self.kitty_asked, self.os_closes, self.focused, self.launches = [], [], [], []

    def confirm_os_window_close(self, os_window_id):
        self.kitty_asked.append(('window', os_window_id))

    def quit(self, *args):
        self.kitty_asked.append(('quit', None))

    def set_active_window(self, w, switch_os_window_if_needed=False):
        self.focused.append(w.id)

    def mark_os_window_for_close(self, os_window_id, request_type='imperative'):
        self.os_closes.append((os_window_id, request_type))


def _install_close_stubs():
    from kitty import fast_data_types as fdt
    fdt.IMPERATIVE_CLOSE_REQUESTED, fdt.NO_CLOSE_REQUESTED, fdt.CLOSE_BEING_CONFIRMED = 'imperative', 'no', 'confirming'
    fdt.quit_requests = []
    fdt.set_application_quit_request = fdt.quit_requests.append
    launch_mod = types.ModuleType('kitty.launch')
    launch_mod.fail = False

    def parse_launch_args(args):
        # Options up to the command, as kitty's own parser reads them.
        i = next(i for i, a in enumerate(args) if not a.startswith('--'))
        return types.SimpleNamespace(opts=args[:i], args=args[i:])

    def launch(boss, opts, args, target_tab=None):
        boss.launches.append((opts, args))
        if launch_mod.fail:
            return None
        w = Window(500 + len(boss.launches))
        w.actions_on_close, w.user_vars = [], {'deck_dialog': '1'}
        target_tab.tm.tabs.append(Tab(900 + len(boss.launches), [w]))
        target_tab.tm.tabs[-1].tm = target_tab.tm
        return w

    launch_mod.parse_launch_args, launch_mod.launch = parse_launch_args, launch
    sys.modules['kitty.launch'] = launch_mod
    return fdt, launch_mod


class CloseDialogTest(unittest.TestCase):
    def setUp(self):
        self.fdt, self.launch = _install_close_stubs()
        self.launch.fail = False
        watcher._dialog.clear()
        # A fresh class each time: the hooks patch the class, as they do kitty's Boss.
        cls = type('KittyBoss', (CloseBoss,), {})
        t1 = Tab(10, [Window(1, Geo(0, 0, 50, 100)), Window(2, Geo(50, 0, 100, 100))])
        self.boss = cls(TabManager([t1, Tab(20, [Window(3)])]))
        _boss_holder['boss'] = self.boss
        watcher._install_close_hooks(self.boss)

    def dialog(self):
        return self.boss.window_id_map[watcher._dialog['win']]

    def test_closing_the_window_opens_one_dialog_for_the_whole_deck(self):
        self.boss.confirm_os_window_close(1)
        self.assertEqual(self.boss.kitty_asked, [], "kitty's own prompt is not shown")
        opts, args = self.boss.launches[0]
        self.assertIn('--type=tab', opts)
        self.assertIn('--var=deck_dialog=1', opts)
        self.assertEqual(args[1:], ['confirm-close'])
        # Asking again brings the open dialog forward instead of opening another.
        self.boss.confirm_os_window_close(1)
        self.assertEqual(len(self.boss.launches), 1)
        self.assertEqual(self.boss.focused, [self.dialog().id])

    def test_close_closes_the_window(self):
        self.boss.confirm_os_window_close(1)
        watcher.on_set_user_var(self.boss, self.dialog(), {'key': 'deck_close', 'value': 'close'})
        self.assertEqual(self.boss.os_closes, [(1, 'imperative')])
        self.assertEqual(self.boss.closed, [])
        # The dialog then goes with the window; that is not a second answer.
        watcher._on_dialog_closed(self.dialog())
        self.assertEqual(self.boss.os_closes, [(1, 'imperative')])

    def test_keep_keeps_the_window_and_closes_the_dialog(self):
        self.boss.confirm_os_window_close(1)
        w = self.dialog()
        watcher.on_set_user_var(self.boss, w, {'key': 'deck_close', 'value': 'keep'})
        self.assertEqual(self.boss.os_closes, [(1, 'no')])
        self.assertEqual(self.boss.closed, [w.id])
        # Closing the deck later asks again.
        self.boss.confirm_os_window_close(1)
        self.assertEqual(len(self.boss.launches), 2)

    def test_a_dialog_closed_without_an_answer_keeps_the_deck(self):
        self.boss.confirm_os_window_close(1)
        watcher._on_dialog_closed(self.dialog())
        self.assertEqual(self.boss.os_closes, [(1, 'no')])
        # Unless the answer was already on the window.
        self.boss.confirm_os_window_close(1)
        w = self.dialog()
        w.user_vars['deck_close'] = 'close'
        watcher._on_dialog_closed(w)
        self.assertEqual(self.boss.os_closes[-1], (1, 'imperative'))

    def test_the_daemon_hears_that_you_said_yes(self):
        daemon = Listener(watcher._SOCK)
        try:
            self.boss.confirm_os_window_close(1)
            watcher.on_set_user_var(self.boss, self.dialog(), {'key': 'deck_close', 'value': 'close'})
            self.assertIn({'op': 'leaving', 'whole': True}, daemon.wait(1))
        finally:
            daemon.close()

    def test_one_window_of_two_lists_only_its_own_sessions(self):
        other = TabManager([Tab(30, [Window(4)])], os_window_id=2)
        self.boss.all_tab_managers.append(other)
        self.boss.os_window_map[2] = other
        daemon = Listener(watcher._SOCK)
        try:
            self.boss.confirm_os_window_close(1)
            self.assertEqual(self.boss.launches[0][1][1:], ['confirm-close', '--windows', '1,2,3'])
            watcher.on_set_user_var(self.boss, self.dialog(), {'key': 'deck_close', 'value': 'close'})
            self.assertIn({'op': 'leaving', 'whole': False}, daemon.wait(1))
            self.assertEqual(self.boss.os_closes, [(1, 'imperative')])
        finally:
            daemon.close()

    def test_other_windows_user_vars_are_not_answers(self):
        self.boss.confirm_os_window_close(1)
        watcher.on_set_user_var(self.boss, self.boss.window_id_map[1], {'key': 'deck_close', 'value': 'close'})
        self.assertEqual(self.boss.os_closes, [])

    def test_quit_asks_the_same_way(self):
        self.boss.quit()
        self.assertEqual(self.boss.kitty_asked, [])
        self.assertEqual(self.boss.launches[0][1][1:], ['confirm-close', '--quit'])
        self.assertEqual(self.fdt.quit_requests, ['confirming'])
        watcher.on_set_user_var(self.boss, self.dialog(), {'key': 'deck_close', 'value': 'close'})
        self.assertEqual(self.fdt.quit_requests, ['confirming', 'imperative'])

    def test_kitty_asks_when_the_dialog_cannot_open(self):
        self.launch.fail = True
        self.boss.confirm_os_window_close(1)
        self.boss.quit()
        self.assertEqual(self.boss.kitty_asked, [('window', 1), ('quit', None)])
        # An OS window kitty doesn't know is kitty's business too.
        self.launch.fail = False
        self.boss.confirm_os_window_close(77)
        self.assertEqual(self.boss.kitty_asked[-1], ('window', 77))

    def test_hooks_install_once_and_keep_kittys_action_info(self):
        cls = type(self.boss)
        hooked = cls.quit
        watcher._install_close_hooks(self.boss)
        self.assertIs(cls.quit, hooked)
        self.assertEqual(cls.quit.__name__, 'quit')

    def test_the_dialogs_tab_says_what_it_is(self):
        self.boss.confirm_os_window_close(1)
        tab = self.dialog().tab
        t = tab_bar.draw_title({'fmt': Fmt(), 'title': 'x', 'tab_id': tab.id, 'index': 3})
        self.assertIn('Close the deck?', t)


# ---- watcher.py: the click that focuses the rail -----------------------------------

class FocusClickTests(unittest.TestCase):
    """kitty keeps the press and the release of a click that focuses a pane."""

    def setUp(self):
        fdt = sys.modules['kitty.fast_data_types']
        self.sent, self.redirected = [], []
        new = dict(PRESS=0, RELEASE=1, DRAG=2, GLFW_MOUSE_BUTTON_LEFT=0,
                   cell_size_for_window=lambda osw: (10, 20),
                   get_mouse_data_for_window=lambda osw, tab, win: {'cell_x': 5, 'cell_y': 8},
                   redirect_mouse_handling=self.redirected.append,
                   send_mouse_event=lambda screen, x, y, button, action, mods, px, py: self.sent.append((action, x, y, px, py)))
        for name, value in new.items():
            setattr(fdt, name, value)
            self.addCleanup(delattr, fdt, name)

        class ClickBoss(Boss):
            mouse_handler = None

            def switch_focus_to_in_active_tab(self, window_id):
                self.window_id_map[window_id].written.append('focus')

            def mouse_event(self, *args):
                pass

        self.rail, self.pane = Window(7, Geo(5, 0, 265, 900), rail=True, columns=26), Window(8)
        self.rail.screen.lines = 44
        self.rail.show_title_bar = True
        for w in (self.rail, self.pane):
            w.os_window_id, w.tab_id = 1, 10
        self.boss = ClickBoss(TabManager([Tab(10, [self.rail, self.pane])]))
        watcher._install_click_hook(self.boss)

    def mouse(self, x, y, button=-1, held=0, action=-1):
        self.boss.mouse_handler(types.SimpleNamespace(x=x, y=y, button=button, currently_pressed_button=held, action=action))

    def test_a_drag_reaches_the_rail_however_long_the_button_was_held_first(self):
        self.boss.switch_focus_to_in_active_tab(7)
        self.assertEqual(self.rail.written, [watcher.RAIL_KEYBOARD_FOCUS, 'focus'], 'the rail has no click to guess at')
        self.assertEqual((self.redirected, self.sent), ([True], []))
        self.mouse(65, 200)
        self.mouse(900, 300.4)  # over the pane beside it: still the rail's
        self.mouse(75, 700, button=0, held=-1, action=0)
        self.assertEqual(self.sent, [(0, 5, 8, 55, 170), (2, 6, 9, 60, 180), (2, 25, 14, 895, 280), (1, 7, 34, 70, 680)])
        self.assertEqual((self.redirected, self.boss.mouse_handler), ([True, False], None))

    def test_a_click_without_moving(self):
        self.boss.switch_focus_to_in_active_tab(7)
        self.mouse(60, 190, button=0, held=-1, action=0)
        self.assertEqual([s[:3] for s in self.sent], [(0, 5, 8), (1, 5, 8)])
        self.assertIsNone(self.boss.mouse_handler)

    def test_another_button_is_no_click(self):
        self.boss.switch_focus_to_in_active_tab(7)
        self.mouse(60, 190, button=1, held=-1, action=0)
        self.assertEqual((self.sent, self.redirected, self.boss.mouse_handler), ([], [True, False], None))

    def test_other_panes_are_left_alone(self):
        self.boss.switch_focus_to_in_active_tab(8)
        self.assertEqual((self.pane.written, self.redirected, self.boss.mouse_handler), (['focus'], [], None))
        # Nor is kitty's own use of the mouse disturbed (choosing a pane by clicking it).
        self.boss.mouse_handler = mine = lambda ev: None
        self.boss.switch_focus_to_in_active_tab(7)
        self.assertEqual((self.redirected, self.boss.mouse_handler), ([], mine))

    def test_the_mouse_is_given_back_whatever_goes_wrong(self):
        import contextlib
        import io
        self.boss.switch_focus_to_in_active_tab(7)
        self.rail.geometry = None
        with contextlib.redirect_stderr(io.StringIO()):
            self.mouse(60, 190)
        self.assertEqual((self.redirected, self.boss.mouse_handler), ([True, False], None))
        # The rail closed under it.
        self.boss.switch_focus_to_in_active_tab(7)
        self.boss.active_tab_manager = None
        self.boss.all_tab_managers = []
        self.mouse(60, 190)
        self.assertIsNone(self.boss.mouse_handler)

    def test_hooked_once(self):
        hooked = type(self.boss).switch_focus_to_in_active_tab
        watcher._install_click_hook(self.boss)
        self.assertIs(type(self.boss).switch_focus_to_in_active_tab, hooked)


# ---- tab_bar.py: tab titles -------------------------------------------------------

class Fg:
    tab = '<tab>'

    def __getattr__(self, name):
        return f'<{name}>'


class Fmt:
    fg = Fg()


def write_state(windows):
    with open(tab_bar._STATE, 'w') as f:
        json.dump({'rev': 1, 'windows': windows}, f)
    # Make sure the cache notices even within the same mtime tick.
    tab_bar._cache['mtime'] = -1.0


def title(tab_id, index=1, name='zsh'):
    return tab_bar.draw_title({'fmt': Fmt(), 'title': name, 'tab_id': tab_id, 'index': index})


class TabBarTest(unittest.TestCase):
    def setUp(self):
        self.boss, self.t1, self.t2 = two_tabs()

    def tearDown(self):
        if os.path.exists(tab_bar._STATE):
            os.unlink(tab_bar._STATE)

    def test_a_tab_without_sessions_keeps_its_title(self):
        write_state({})
        self.assertEqual(title(20, 2, 'vim'), '2 vim')

    def test_one_session(self):
        write_state({'3': {'status': 'working', 'seen': True, 'since': 0, 'index': 4, 'project': 'api', 'model': 'Sonnet 5.5'}})
        t = title(20)
        self.assertIn('<_5fbf7a>●', t)
        self.assertIn(' 4 api', t)
        self.assertIn('Sonnet 5.5', t)
        self.assertNotIn('m<tab>', t, 'no timer while working')

    def test_the_most_urgent_session_leads_and_the_wait_shows(self):
        old = int((time.time() - 300) * 1000)
        write_state({
            '1': {'status': 'working', 'seen': True, 'since': 0, 'index': 1, 'project': 'api', 'model': 'Opus 5.5'},
            '2': {'status': 'needs_you', 'seen': False, 'since': old, 'index': 2, 'project': 'web', 'model': 'Sonnet 5.5'},
        })
        t = title(10)
        self.assertTrue(t.startswith('<_f5a524>◆'), t)
        self.assertIn(' 2 web +1', t)
        self.assertIn(' 5m', t)
        self.assertNotIn('Opus', t, 'mixed models: none shown')

    def test_background_work_is_purple_and_below_working(self):
        write_state({
            '1': {'status': 'background', 'seen': True, 'since': 0, 'index': 1, 'project': 'api'},
            '2': {'status': 'your_turn', 'seen': True, 'since': 0, 'index': 2, 'project': 'web'},
        })
        t = title(10)
        self.assertTrue(t.startswith('<_b04cff>◐'), t)
        self.assertIn(' 1 api +1', t)
        self.assertNotIn('m<tab>', t, 'no timer: nothing waits on you')
        write_state({
            '1': {'status': 'background', 'seen': True, 'since': 0, 'index': 1, 'project': 'api'},
            '2': {'status': 'working', 'seen': True, 'since': 0, 'index': 2, 'project': 'web'},
        })
        self.assertTrue(title(10).startswith('<_5fbf7a>●'), 'working leads')

    def test_a_crowded_tab_shows_counts(self):
        wins = [Window(i) for i in range(1, 7)]
        tab = Tab(30, wins)
        _boss_holder['boss'] = Boss(TabManager([tab]))
        write_state({str(i): {'status': 'working' if i < 5 else 'your_turn', 'seen': False, 'since': 0, 'index': i, 'project': 'p'} for i in range(1, 7)})
        t = title(30)
        self.assertIn('●2', t)
        self.assertIn('●4', t)
        self.assertIn('+5', t)

    def test_unknown_status_and_broken_state_do_not_break_titles(self):
        write_state({'3': {'status': 'from_the_future', 'index': 1, 'project': 'x'}})
        self.assertIn('◌', title(20))
        with open(tab_bar._STATE, 'w') as f:
            f.write('{not json')
        tab_bar._cache['mtime'] = -1.0
        tab_bar._cache['data'] = {}
        self.assertEqual(title(20, 3, 'sh'), '3 sh')
        os.unlink(tab_bar._STATE)
        self.assertEqual(title(20, 3, 'sh'), '3 sh')

    def test_elapsed(self):
        now = time.time() * 1000
        self.assertEqual(tab_bar._elapsed(now - 30_000), '')
        self.assertEqual(tab_bar._elapsed(now - 125_000), ' 2m')
        self.assertEqual(tab_bar._elapsed(now - 3_900_000), ' 1h05')
        self.assertEqual(tab_bar._elapsed(now + 60_000), '', 'future timestamps are not negative')


class FakeCursor:
    def __init__(self):
        self.x, self.fg, self.bg, self.bold = 0, 0, 0, False


class FakeScreen:
    """A line of cells, as kitty's tab bar screen: draw() writes at the cursor."""

    def __init__(self, columns):
        self.columns = columns
        self.cursor = FakeCursor()
        self.cells = [' '] * columns
        self.bgs = [0] * columns

    def draw(self, text):
        for ch in text:
            if self.cursor.x < self.columns:
                self.cells[self.cursor.x] = ch
                self.bgs[self.cursor.x] = self.cursor.bg
            self.cursor.x += 1

    def text(self):
        return ''.join(self.cells)


class HeaderTest(unittest.TestCase):
    def setUp(self):
        self.boss, self.t1, self.t2 = two_tabs()
        self.t3 = Tab(30, [Window(4)])
        self.boss.all_tab_managers[0].tabs.append(self.t3)
        self.t3.tm = self.boss.all_tab_managers[0]
        self.write({
            '1': {'status': 'your_turn', 'seen': True, 'project': 'api', 'index': 1},
            '2': {'status': 'needs_you', 'seen': False, 'project': 'docs', 'index': 2, 'since': int((time.time() - 300) * 1000)},
            '3': {'status': 'working', 'project': 'web', 'index': 3},
        }, usage={'five_hour': 23.4, 'seven_day': 91})

    def tearDown(self):
        if os.path.exists(tab_bar._STATE):
            os.unlink(tab_bar._STATE)

    def write(self, windows, usage=None):
        with open(tab_bar._STATE, 'w') as f:
            json.dump({'rev': 1, 'windows': windows, 'usage': usage or {}}, f)
        tab_bar._cache['mtime'] = -1.0

    def plain(self, parts):
        return ''.join(t for t, _ in parts)

    def test_a_pill_names_the_workspace_as_the_rail_does(self):
        # Two projects: a session group, by number; the most urgent one's wait.
        self.assertEqual(self.plain(tab_bar.pill(self.t1, 1)), '◆○ Session group 1 5m')
        self.assertEqual(self.plain(tab_bar.pill(self.t1, 1, name_max=8)), '◆○ Group 1 5m')
        self.assertEqual(self.plain(tab_bar.pill(self.t2, 2)), '● 2 web')
        self.assertEqual(self.plain(tab_bar.pill(self.t2, 2, name_max=2)), '● 2 w…')
        self.assertEqual(self.plain(tab_bar.pill(self.t3, 3)), '3 new session', 'no session yet')
        # The name you gave it comes first.
        self.t1.name = 'Games'
        self.assertEqual(self.plain(tab_bar.pill(self.t1, 1)), '◆○ 1 Games 5m')
        self.t1.name = ''
        # One project: its name, once.
        self.write({'1': {'status': 'your_turn', 'seen': True, 'project': 'fish', 'index': 1},
                    '2': {'status': 'working', 'project': 'fish', 'index': 2}})
        self.assertEqual(self.plain(tab_bar.pill(self.t1, 1)), '●○ 1 fish')
        # Zoomed (F8): the rail and the other panes are hidden; the pill says so.
        self.t1.current_layout = types.SimpleNamespace(name='stack')
        self.assertEqual(self.plain(tab_bar.pill(self.t1, 1)), '●○ 1 fish ⤢ F8')
        self.assertTrue(watcher.zoomed(self.t1))
        self.assertEqual([t.get('zoomed') for t in watcher._tabs(self.boss)][:1], [True])
        self.t1.current_layout = types.SimpleNamespace(name='splits')
        self.assertFalse(watcher.zoomed(self.t1))

    def test_meters_show_what_is_left(self):
        parts = tab_bar.usage_meters({'five_hour': 23.4, 'seven_day': 91})
        self.assertEqual(self.plain(parts), '5h ▰▰▰▱  7d ▱▱▱▱')
        self.assertEqual(dict(parts)['▰▰▰▱'], 0x5fbf7a)
        self.assertEqual(tab_bar.usage_meters({'five_hour': 'x'}), [])

    def test_pills_are_centered_clear_of_the_brand_and_the_meters(self):
        self.assertEqual(tab_bar.plan(100, [10, 10], 0), (100 - 21) // 2)
        self.assertEqual(tab_bar.plan(30, [10, 10], 0), len(tab_bar.BRAND) + 1, 'never over the brand')
        self.assertEqual(tab_bar.plan(60, [10, 10], 20), 60 - 20 - 21, 'pushed left of the meters')

    def draw_all(self, columns=100, active=2):
        sc = FakeScreen(columns)
        ends = []
        tabs = [self.t1, self.t2, self.t3]
        for i, t in enumerate(tabs, 1):
            data = types.SimpleNamespace(tab_id=t.id, title='x', is_active=(i == active))
            before = sc.cursor.x
            end = tab_bar.draw_tab(None, sc, data, before, 30, i, i == len(tabs), None)
            ends.append((before, end))
        return sc, ends

    def kitty_update(self, columns, active):
        """The bar drawn as kitty 0.47's TabBar.update draws it: every tab measured alone
        first, then drawn, stopping (with " …") where the next one's measure won't fit."""
        tabs = [self.t1, self.t2, self.t3]
        data = [types.SimpleNamespace(tab_id=t.id, title='x', is_active=(i == active)) for i, t in enumerate(tabs, 1)]
        sc = FakeScreen(columns)
        ed = types.SimpleNamespace(for_layout=True)
        default_max = max(1, columns // len(data) - 1)
        ideal, maxes, extra, active_idx = [], [], 0, 0
        for i, d in enumerate(data):
            sc.cursor.x = 0
            tab_bar.draw_tab(None, sc, d, 0, columns - 2, i + 1, i == len(data) - 1, ed)
            ideal.append(max(1, sc.cursor.x))
            maxes.append(default_max)
            if d.is_active:
                active_idx = i
            if ideal[i] < default_max:
                maxes[i] = ideal[i]
                extra += default_max - ideal[i]
        if extra > 0 and ideal[active_idx] > maxes[active_idx]:
            maxes[active_idx] += min(extra, ideal[active_idx] - maxes[active_idx])
        sc = FakeScreen(columns)
        ed.for_layout = False
        for i, d in enumerate(data):
            tab_bar.draw_tab(None, sc, d, sc.cursor.x, maxes[i], i + 1, i == len(data) - 1, ed)
            if i < len(data) - 1 and sc.cursor.x > columns - maxes[i + 1]:
                return sc.text()[:columns - 2] + ' …'
        return sc.text()

    def test_kitty_draws_every_pill_whichever_is_active(self):
        for active in (1, 2, 3):
            text = self.kitty_update(110, active)
            self.assertNotIn('…', text, f'tab {active} active: {text}')
            self.assertIn('3 new session', text)
            self.assertTrue(text.rstrip().endswith('7d ▱▱▱▱'), text)

    def test_the_bar_brand_left_pills_centered_meters_right(self):
        sc, ends = self.draw_all()
        text = sc.text()
        self.assertTrue(text.startswith(' ✻ deck '))
        self.assertTrue(text.rstrip().endswith('5h ▰▰▰▱  7d ▱▱▱▱'))
        first = text.index('◆○ Session group 1')
        last_end = ends[-1][1]
        # Centered: as much room left of the pills as right of them (give or take one).
        self.assertLessEqual(abs((first - 1) - (100 - last_end)), 2, text)
        # kitty learns each pill's cells from the cursor: they follow one another, and the
        # active one (2) is the one drawn on the pill background.
        self.assertEqual([e[0] for e in ends[1:]], [e[1] for e in ends[:-1]])
        web = text.index('● 2 web')
        self.assertEqual(sc.bgs[web], tab_bar._rgb(tab_bar.PILL_BG))
        self.assertEqual(sc.bgs[first], 0)

    def test_a_narrow_bar_shortens_names_and_the_meters_give_way(self):
        sc, _ = self.draw_all(columns=58)
        text = sc.text()
        self.assertIn('3 new s…', text)
        self.assertNotIn('5h', text, 'no room for the meters: the pills win')
        self.assertIn('◆○ Group 1 5m', text)


class RailWidthTest(unittest.TestCase):
    """A rail width you set (its edge dragged, the resize keys) is kept; the window being
    resized is not mistaken for it."""

    def setUp(self):
        # 10 px a column: the rail 28 columns (280 px), a session beside it.
        self.rail = Window(9, Geo(0, 0, 280, 500), rail=True, columns=28)
        self.pane = Window(1, Geo(280, 0, 1000, 500), columns=72)
        self.tab = Tab(10, [self.rail, self.pane])
        self.boss = Boss(TabManager([self.tab]))
        watcher._rail_seen.clear()
        watcher._dragged.clear()
        watcher._dragged.add(10)
        watcher._note_widths(self.boss, 28)

    def test_a_session_widened_at_the_rails_cost_is_no_new_width(self):
        watcher._dragged.clear()
        self.tab.active_window = self.pane             # the resize keys, on the session
        self.set_rail(200, 20)
        self.assertIsNone(watcher.user_width(self.boss, 28))
        self.tab.active_window = self.rail             # the same keys, on the rail
        self.assertEqual(watcher.user_width(self.boss, 28), 20)

    def test_a_session_moved_past_the_rail_is_no_new_width(self):
        from kitty.layout.splits import Pair
        root = Pair()
        root.one, root.two = 1, 9
        self.tab.current_layout.pairs_root = root
        self.set_rail(400, 40)
        self.assertIsNone(watcher.user_width(self.boss, 28))
        root.one, root.two = 9, 1
        self.assertEqual(watcher.user_width(self.boss, 28), 40)

    def test_a_drag_shorter_than_a_tick_is_heard(self):
        watcher._dragged.clear()
        boss = self.boss

        def start(*args):
            boss.drag_resize_of_window = types.SimpleNamespace(is_active=True, tab_id=10)
            return True

        boss.drag_resize_start = start
        watcher._watch_drags(boss)
        hooked = boss.drag_resize_start
        watcher._watch_drags(boss)
        self.assertIs(boss.drag_resize_start, hooked, 'once')
        self.assertTrue(boss.drag_resize_start(1, 2))
        boss.drag_resize_of_window = types.SimpleNamespace(is_active=False)
        self.set_rail(400, 40)
        self.assertEqual(watcher.user_width(boss, 28), 40)

    def set_rail(self, px, cols):
        self.rail.geometry = Geo(0, 0, px, 500)
        self.rail.screen.columns = cols
        self.pane.geometry = Geo(px, 0, 1000, 500)

    def test_a_dragged_edge_is_the_new_width(self):
        self.assertIsNone(watcher.user_width(self.boss, 28), 'nothing moved')
        self.set_rail(400, 40)
        self.assertEqual(watcher.user_width(self.boss, 28), 40)

    def test_a_pixel_of_rounding_is_still_the_same_window(self):
        self.set_rail(400, 40)
        self.pane.geometry = Geo(400, 0, 999, 500)     # kitty rounding the split
        self.assertEqual(watcher.user_width(self.boss, 28), 40)

    def test_the_window_resizing_is_not_you(self):
        self.set_rail(330, 33)
        self.pane.geometry = Geo(330, 0, 1200, 500)    # the whole tab got wider
        self.assertIsNone(watcher.user_width(self.boss, 28))

    def test_a_rail_not_yet_at_the_width_is_not_yours_to_keep(self):
        watcher._rail_seen.clear()
        self.set_rail(150, 15)
        watcher._note_widths(self.boss, 28)            # just opened, not pinned yet
        self.set_rail(280, 28)
        self.assertIsNone(watcher.user_width(self.boss, 28))

    def test_a_font_change_alone_is_not_a_resize(self):
        self.rail.screen.columns = 24                  # same pixels, bigger cells
        self.assertIsNone(watcher.user_width(self.boss, 28))

    def test_a_drag_in_progress_is_left_alone(self):
        watcher._rail_cfg['cfg'] = {'enabled': True, 'width': 28}
        self.boss.drag_resize_of_window = types.SimpleNamespace(is_active=True)
        self.set_rail(400, 40)
        calls = []
        real = watcher._deck
        watcher._deck = lambda: types.SimpleNamespace(reconcile_rails=lambda *a: calls.append(a))
        try:
            watcher._keep_rails(self.boss)
            self.assertEqual(calls, [], 'not pinned back mid-drag')
            # Let go: the width is taken, and the rails held to it.
            self.boss.drag_resize_of_window = types.SimpleNamespace(is_active=False)
            daemon = Listener(watcher._SOCK)
            try:
                watcher._keep_rails(self.boss)
                self.assertIn({'op': 'rail_width', 'width': 40}, daemon.wait(1))
            finally:
                daemon.close()
            self.assertEqual(calls[-1][2], 40)
            self.assertEqual(watcher._rail_cfg['cfg']['width'], 40)
        finally:
            watcher._deck = real
            watcher._rail_cfg['cfg'] = None


class PaneHeaderTest(unittest.TestCase):
    def setUp(self):
        self.boss, self.t1, self.t2 = two_tabs()
        rail = Window(9, rail=True)
        rail.tab = self.t1
        self.t1.wins.append(rail)

    def tearDown(self):
        if os.path.exists(title_bar._STATE):
            os.unlink(title_bar._STATE)

    def data(self, wid, title='zsh'):
        return types.SimpleNamespace(title=title, is_active=True, window_id=wid, tab_id=10)

    def write(self, windows):
        with open(title_bar._STATE, 'w') as f:
            json.dump({'rev': 1, 'windows': windows}, f)
        title_bar._cache['mtime'] = -1.0

    def plain(self, text):
        import re
        return re.sub(r'\x1b\[[0-9:;]*m', '', text)

    def test_a_session_pane_says_who_and_how_it_is(self):
        old = int((time.time() - 300) * 1000)
        self.write({'1': {'status': 'needs_you', 'seen': False, 'since': old, 'index': 2, 'project': 'docs', 'branch': 'feat/x', 'model': 'Opus 5.5'}})
        t = title_bar.draw_window_title(self.data(1))
        self.assertEqual(self.plain(t), ' ◆ 2 docs  ⎇ feat/x · Opus 5.5  needs you 5m ')
        self.assertIn('\x1b[38:2:245:165:36m', t, 'in the needs-you color')

    def test_seen_working_and_bare_sessions(self):
        self.write({'1': {'status': 'your_turn', 'seen': True, 'since': 0, 'index': 1, 'project': 'api'},
                    '2': {'status': 'working', 'since': 0, 'index': 3, 'project': 'web', 'title': 'Fix the login'}})
        self.assertEqual(self.plain(title_bar.draw_window_title(self.data(1))), ' ○ 1 api  your turn ')
        self.assertEqual(self.plain(title_bar.draw_window_title(self.data(2))), ' ● 3 web · Fix the login  working ')

    def test_the_rail_and_plain_panes(self):
        self.write({})
        self.assertEqual(self.plain(title_bar.draw_window_title(self.data(9))), ' ✻ sessions ')
        self.assertEqual(title_bar.draw_window_title(self.data(3, 'vim notes')), ' vim notes ')
        os.unlink(title_bar._STATE)
        self.assertEqual(title_bar.draw_window_title(self.data(3, 'sh')), ' sh ', 'no state: the title')

    def test_a_zoomed_pane_has_a_header_that_says_so(self):
        self.write({'1': {'status': 'working', 'since': 0, 'index': 1, 'project': 'api'}})
        self.t1.current_layout = Layout('stack')
        self.t1.force_show_title_bars = False
        self.t2.force_show_title_bars = False
        watcher._forced_headers.clear()
        watcher.keep_zoom_headers(self.boss)
        self.assertTrue(self.t1.force_show_title_bars, 'one pane showing: kitty would draw no header')
        self.assertFalse(self.t2.force_show_title_bars, 'a tab of one pane: nothing hidden')
        self.assertEqual(self.t1.relayouts, 1)
        self.assertEqual(self.plain(title_bar.draw_window_title(self.data(1))), ' ● 1 api  working ⤢ zoomed · F8 shows all ')
        watcher.keep_zoom_headers(self.boss)
        self.assertEqual(self.t1.relayouts, 1, 'once')
        # Back to the splits: the header goes, as kitty would have it.
        self.t1.current_layout = Layout('splits')
        watcher.keep_zoom_headers(self.boss)
        self.assertFalse(self.t1.force_show_title_bars)
        self.assertNotIn('zoomed', title_bar.draw_window_title(self.data(1)))
        # kitty forcing headers on itself (a pane being dragged): left to kitty.
        self.t2.force_show_title_bars = True
        watcher.keep_zoom_headers(self.boss)
        self.assertTrue(self.t2.force_show_title_bars)


class HotReloadTest(unittest.TestCase):
    """An upgrade swaps a running kitty's watcher for the new one, without a restart."""

    OLD = (
        "_timer = {'started': False}\n"
        "calls = []\n"
        "def _tick(timer_id):\n    calls.append(('old tick', timer_id))\n"
        "def on_load(boss, data):\n"
        "    if not _timer['started']:\n"
        "        _timer['started'] = True\n"
        "        from kitty.fast_data_types import add_timer\n"
        "        add_timer(_tick, 0.5, True)\n"
        "def on_focus_change(boss, window, data):\n    calls.append('old focus')\n"
        "def helper():\n    return 'old'\n"
        "def on_close(boss, window, data, extra='x'):\n    return helper()\n"
    )
    NEW = (
        "_timer = {'started': False}\n"
        "calls = []\n"
        "def _tick(timer_id):\n    calls.append(('new tick', timer_id))\n"
        "def on_load(boss, data):\n"
        "    calls.append('loaded')\n"
        "    if not _timer['started']:\n"
        "        _timer['started'] = True\n"
        "        from kitty.fast_data_types import add_timer\n"
        "        add_timer(_tick, 0.5, True)\n"
        "def on_focus_change(boss, window, data):\n    calls.append('new focus')\n"
        "def helper():\n    return 'new'\n"
        "def on_close(boss, window, data):\n    return helper() + ' close'\n"
        "def on_resize(boss, window, data):\n    calls.append('new resize')\n"
    )

    def setUp(self):
        import runpy
        self.dir = tempfile.mkdtemp(prefix='cdhot-', dir='/tmp')
        self.path = os.path.join(self.dir, 'watcher.py')
        with open(self.path, 'w') as f:
            f.write(self.OLD)
        fdt = sys.modules['kitty.fast_data_types']
        self.saved_timers, fdt.timers = fdt.timers, []
        self.old = runpy.run_path(self.path)
        self.old['on_load'](None, {})
        self.timer = fdt.timers[-1][0]
        # kitty's loaded-watcher registry, its list for new panes, and one pane's copy.
        self.kw = types.ModuleType('kitty.window')
        new_panes = types.SimpleNamespace(on_focus_change=[self.old['on_focus_change']], on_close=[self.old['on_close']], on_resize=[])
        self.kw.global_watchers = lambda: new_panes
        self.pane = Window(1)
        self.pane.watchers = types.SimpleNamespace(on_focus_change=[self.old['on_focus_change']], on_close=[self.old['on_close']], on_resize=[])
        self.launch = types.ModuleType('kitty.launch')
        self.launch.watcher_modules = {self.path: self.old}
        self.saved = {k: sys.modules.get(k) for k in ('kitty.window', 'kitty.launch')}
        sys.modules['kitty.window'], sys.modules['kitty.launch'] = self.kw, self.launch
        self.boss = Boss(TabManager([Tab(10, [self.pane])]))
        with open(self.path, 'w') as f:
            f.write(self.NEW)

    def tearDown(self):
        import shutil
        for k, v in self.saved.items():
            if v is None:
                sys.modules.pop(k, None)
            else:
                sys.modules[k] = v
        shutil.rmtree(self.dir, ignore_errors=True)
        sys.modules['kitty.fast_data_types'].timers = self.saved_timers

    def test_what_kitty_holds_runs_the_new_code(self):
        self.assertEqual(deck.hot_reload(self.boss, self.path), 'ok')
        new = self.launch.watcher_modules[self.path]
        self.assertIsNot(new, self.old)
        self.assertEqual(new['calls'], ['loaded'])
        self.pane.watchers.on_focus_change[0](self.boss, self.pane, {})
        self.timer(7)
        self.assertEqual(new['calls'], ['loaded', 'new focus', ('new tick', 7)])
        self.assertEqual(self.old['calls'], [], 'the old code no longer runs')
        self.assertEqual(self.pane.watchers.on_close[0](self.boss, self.pane, {}), 'new close',
                         'a different signature forwards too')
        self.assertEqual(len(sys.modules['kitty.fast_data_types'].timers), 1, 'still one timer')
        # A hook the old watcher didn't have reaches existing panes and new ones.
        self.assertEqual(self.pane.watchers.on_resize, [new['on_resize']])
        self.assertEqual(self.kw.global_watchers().on_resize, [new['on_resize']])

    def test_a_rail_whose_text_was_cut_is_told_once(self):
        fdt = sys.modules['kitty.fast_data_types']
        rail, pane = Window(7, rail=True), Window(8)
        boss = Boss(TabManager([Tab(10, [rail, pane])]))
        fdt.timers = []
        # Squeezed and back, as kitty does while a pane moves in; the pane beside it too.
        for w in (rail, pane, rail):
            watcher.on_resize(boss, w, {})
        self.assertEqual((len(fdt.timers), rail.written), (1, []), 'once things are in place')
        fdt.timers[0][0](None)
        self.assertEqual((rail.written, pane.written), ([watcher.RAIL_REDRAW], []))
        # The next time too, and a rail gone by then is no trouble.
        gone = Window(9, rail=True)
        watcher.on_resize(boss, rail, {})
        watcher.on_resize(boss, gone, {})
        for fire, _, _ in fdt.timers[1:]:
            fire(None)
        self.assertEqual((rail.written, gone.written), ([watcher.RAIL_REDRAW] * 2, []))

    def test_twice_in_a_row(self):
        deck.hot_reload(self.boss, self.path)
        with open(self.path, 'w') as f:
            f.write(self.NEW.replace("'new'", "'newer'"))
        self.assertEqual(deck.hot_reload(self.boss, self.path), 'ok')
        self.assertEqual(self.pane.watchers.on_close[0](self.boss, self.pane, {}), 'newer close')

    def test_a_broken_new_watcher_leaves_the_old_one_running(self):
        with open(self.path, 'w') as f:
            f.write('def on_load(:\n')
        self.assertTrue(deck.hot_reload(self.boss, self.path).startswith('failed'))
        self.pane.watchers.on_focus_change[0](self.boss, self.pane, {})
        self.assertEqual(self.old['calls'], ['old focus'])

    def test_a_watcher_kitty_never_loaded(self):
        self.assertEqual(deck.hot_reload(self.boss, os.path.join(self.dir, 'other.py')), 'not-loaded')


def tearDownModule():
    import shutil
    shutil.rmtree(RUNTIME, ignore_errors=True)


if __name__ == '__main__':
    unittest.main()
