"""The widget's popup, for real: its QML loaded offscreen with a made-up deck behind it
(popup.qml), mouse and keyboard included. Needs PySide6 and Plasma 6's QML modules; skipped
without them (as on CI). Run: python3 -m unittest plasmoid/tests/test_popup.py
"""
import http.server
import json
import os
import re
import shutil
import tempfile
import threading
import unittest

os.environ['QT_QPA_PLATFORM'] = 'offscreen'
os.environ['QT_QUICK_BACKEND'] = 'software'
os.environ['XDG_CONFIG_HOME'] = os.environ['XDG_CACHE_HOME'] = tempfile.mkdtemp(prefix='cd-qml-')
os.environ.pop('DBUS_SESSION_BUS_ADDRESS', None)

HERE = os.path.dirname(os.path.abspath(__file__))
UI = os.path.join(HERE, '..', 'package', 'contents', 'ui')

try:
    from PySide6.QtCore import QPoint, QPointF, Qt, QUrl
    from PySide6.QtGui import QGuiApplication
    from PySide6.QtQml import QQmlApplicationEngine, QQmlComponent, QQmlExpression, qmlContext
    from PySide6.QtQuick import QQuickItem  # noqa: F401 (window contents become items with it)
    from PySide6.QtTest import QTest
    app = QGuiApplication.instance() or QGuiApplication(['popup'])
    probe = QQmlComponent(QQmlApplicationEngine())
    probe.setData(b'import QtQuick\nimport org.kde.plasma.extras\nimport org.kde.plasma.plasmoid\nItem {}', QUrl())
    MISSING = probe.errorString() if probe.isError() else ''
except ImportError as e:
    MISSING = str(e)


def session(sid, index, tab, window, **extra):
    return {'sid': sid, 'index': index, 'tab': tab, 'tab_index': tab, 'kitty_window': window, 'status': 'working',
            'seen': True, 'since': 0, 'project': sid, 'cwd': '/x/' + sid, **extra}


@unittest.skipIf(MISSING, f'no Plasma QML here: {MISSING}')
class PopupTest(unittest.TestCase):
    def setUp(self):
        self.warnings = []
        self.engine = QQmlApplicationEngine()
        self.engine.warnings.connect(lambda w: self.warnings.extend(x.toString() for x in w))
        self.engine.load(QUrl.fromLocalFile(os.path.join(HERE, 'popup.qml')))
        self.win = self.engine.rootObjects()[0]
        QTest.qWait(200)

    def tearDown(self):
        self.win.close()
        # (Outside Plasma there is no Plasmoid.configuration to read the colors from.)
        ours = [w for w in self.warnings if 'package/contents/ui' in w and ('TypeError' in w or 'ReferenceError' in w)
                and not w.endswith(("'claudeColoredGlyph' of undefined", "'colorNeedsYou' of undefined"))]
        self.assertEqual(ours, [])

    # ---- helpers

    def js(self, code):
        e = QQmlExpression(qmlContext(self.win), self.win, code)
        r = e.evaluate()
        self.assertFalse(e.hasError(), e.error().toString())
        return r[0] if isinstance(r, tuple) else r

    def put(self, **state):
        for name, value in state.items():
            self.js(f'deckRoot.{name} = ({json.dumps(value)})')
        QTest.qWait(700)

    def did(self):
        return json.loads(self.js('JSON.stringify(log)'))

    def find(self, kind):
        def walk(i):
            yield i
            for c in i.childItems():
                yield from walk(c)
        found = [i for i in walk(self.win.contentItem()) if i.metaObject().className().startswith(kind) and i.isVisible()]
        at = lambda i: i.mapToScene(QPointF(0, 0))
        return sorted(found, key=lambda i: (at(i).y(), at(i).x()))

    def center(self, item):
        return item.mapToScene(QPointF(item.width() / 2, item.height() / 2)).toPoint()

    def click(self, item):
        QTest.mouseClick(self.win, Qt.LeftButton, Qt.NoModifier, self.center(item))
        QTest.qWait(100)

    def type(self, text):
        for ch in text:
            QTest.keyClick(self.win, ch)

    # ---- tests

    def test_an_armed_close_stays_with_the_session_it_asked_about(self):
        a, b = session('A', 1, 1, 11), session('B', 2, 2, 12)
        self.put(sessions=[a, b])
        self.click(self.find('ConfirmButton')[0])
        self.put(sessions=[session('B', 1, 2, 12), session('A', 2, 1, 11)])
        self.click(self.find('ConfirmButton')[0])
        self.assertEqual(self.did(), [], 'B is first now, and was never asked about')
        self.click(self.find('ConfirmButton')[1])
        self.assertEqual(self.did(), ['close A --force'])

    def test_an_armed_close_lapses_when_its_tab_holds_another_session(self):
        self.put(sessions=[session('A', 1, 1, 11)])
        self.click(self.find('ConfirmButton')[0])
        self.put(sessions=[session('B', 1, 1, 12)])
        self.click(self.find('ConfirmButton')[0])
        self.assertEqual(self.did(), [])

    def test_a_prompt_goes_to_the_session_it_was_typed_for(self):
        a, b = session('A', 1, 1, 11), session('B', 2, 2, 12)
        self.put(openKeys={'A': True, 'B': True}, sessions=[a, b])
        self.click(self.find('TextArea')[0])
        self.type('for A')
        self.put(sessions=[session('B', 1, 2, 12), session('A', 2, 1, 11)])
        self.assertEqual([t.property('text') for t in self.find('TextArea')], ['', 'for A'])
        QTest.keyClick(self.win, Qt.Key_Return)
        QTest.qWait(100)
        self.assertEqual(self.did(), ['send A "for A"'], 'and it kept the keyboard')

    def test_a_half_typed_prompt_survives_sessions_coming_going_and_tiling(self):
        a = session('A', 1, 1, 11)
        self.put(openKeys={'A': True, 't1': True}, sessions=[a])
        self.click(self.find('TextArea')[0])
        self.type('half')
        self.put(sessions=[session('new', 1, 3, 13), session('A', 2, 1, 11)])
        self.type(' way')
        self.assertEqual([t.property('text') for t in self.find('TextArea')], ['half way'])
        # Tiled with another, its card is a row of the tab's: built anew, the text is back.
        self.put(sessions=[a, session('B', 2, 1, 12)])
        self.assertEqual([t.property('text') for t in self.find('TextArea')], ['half way'])

    def test_a_drag_on_the_map_ends_although_the_panes_change_under_it(self):
        pane = lambda w, x, width: {'window': w, 'x': x, 'y': 0, 'w': width, 'h': 1}
        stale = {'1': {'tab': 1, 'panes': [pane(21, 0, .33), pane(22, .33, .33), pane(23, .66, .34)]}}
        fresh = {'1': {'tab': 1, 'panes': [pane(21, 0, .5), pane(22, .5, .5)]}}
        self.put(openKeys={'t1': True}, sessions=[session('C', 1, 1, 21), session('D', 2, 1, 22)], paneTabs=stale)
        self.put(nextPanes=fresh)
        grip = [g for g in self.find('DragGrip') if g.width() < 400][0]
        p = self.center(grip)
        QTest.mousePress(self.win, Qt.LeftButton, Qt.NoModifier, p)
        for step in (QPoint(40, 0), QPoint(80, 120)):
            QTest.mouseMove(self.win, p + step)
            QTest.qWait(60)
        self.assertTrue(self.js('deckRoot.dragging'))
        QTest.mouseRelease(self.win, Qt.LeftButton, Qt.NoModifier, p + QPoint(80, 120))
        QTest.qWait(100)
        self.assertFalse(self.js('deckRoot.dragging'))

    def test_the_popup_works_by_keyboard(self):
        self.put(sessions=[session('A', 1, 1, 11), session('B', 2, 2, 12)])
        self.js('full.forceActiveFocus()')
        QTest.keyClick(self.win, Qt.Key_Down)
        QTest.keyClick(self.win, Qt.Key_Down)
        QTest.keyClick(self.win, Qt.Key_Return)
        self.assertEqual(self.did(), ['activate B'])
        QTest.keyClick(self.win, Qt.Key_Up)
        QTest.keyClick(self.win, Qt.Key_Space)
        self.assertTrue(self.js('deckRoot.isOpen("A")'))

    def test_nothing_a_session_says_is_fetched(self):
        asked = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                asked.append(self.path)
                self.send_response(404)
                self.end_headers()

            def log_message(self, *args):
                pass

        srv = http.server.HTTPServer(('127.0.0.1', 0), Handler)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        url = f'http://127.0.0.1:{srv.server_port}'
        evil = f'<img src="{url}/label.png"> x'
        reply = (f'![p]({url}/a.png) <img src="{url}/b.png"> ![r][ref]\n\n<IMG\nsrc="{url}/c.png">\n\n'
                 f'<div style="background-image:url({url}/d.png)">x</div>\n\n<link rel="stylesheet" href="{url}/e.css">\n\n'
                 f'`code` ``` ![p]({url}/f.png)\n\n[ref]: {url}/g.png\n')
        self.put(openKeys={'A': True, 't2': True}, replies={'A': reply},
                 sessions=[session('A', 1, 1, 11, last_action=evil, branch=evil, status='background', bg_shells=[evil]),
                           session(evil, 2, 2, 12, last_action=evil), session('C', 3, 2, 13, last_prompt=evil, error=evil)])
        QTest.qWait(800)
        self.assertEqual(asked, [])

    def test_every_file_compiles(self):
        for name in sorted(os.listdir(UI)):
            if name.endswith('.qml'):
                c = QQmlComponent(self.engine, QUrl.fromLocalFile(os.path.join(UI, name)))
                self.assertFalse(c.isError(), c.errorString())


@unittest.skipIf(MISSING, f'no Plasma QML here: {MISSING}')
class IslandTest(unittest.TestCase):
    """The island as a panel holds it, flat or upright. Plasmoid only exists inside Plasma:
    a stand-in answers for it."""

    def load(self, vertical):
        d = tempfile.mkdtemp(prefix='cd-island-')
        self.addCleanup(shutil.rmtree, d, True)
        ui = os.path.join(d, 'IslandUi')
        shutil.copytree(UI, ui)
        with open(os.path.join(ui, 'plasmoid.js'), 'w') as f:
            f.write('.pragma library\nvar configuration = ' + json.dumps(dict(
                collapseAfter=5, maxScreenShare=80, showElapsed=True, spinWhileWorking=False, claudeColoredGlyph=True,
                ownBackground=True, menuButtonSide='right', colorNeedsYou='orange', colorYourTurn='red',
            )) + f'\nvar formFactor = {3 if vertical else 2}\nvar location = 3\n')
        for name in os.listdir(ui):
            if name.endswith('.qml'):
                path = os.path.join(ui, name)
                with open(path) as f:
                    text = f.read()
                text = re.sub(r'\bPlasmoid\.(configuration|formFactor|location)\b', r'PlasmoidStub.\1', text)
                with open(path, 'w') as f:
                    f.write(text.replace('import QtQuick\n', 'import QtQuick\nimport "plasmoid.js" as PlasmoidStub\n', 1))
        shutil.copy(os.path.join(HERE, 'island.qml'), d)
        self.warnings = []
        self.engine = QQmlApplicationEngine()
        self.engine.warnings.connect(lambda w: self.warnings.extend(x.toString() for x in w))
        self.engine.setInitialProperties({'vertical': vertical})
        self.engine.load(QUrl.fromLocalFile(os.path.join(d, 'island.qml')))
        self.assertTrue(self.engine.rootObjects(), self.warnings)
        self.win = self.engine.rootObjects()[0]
        self.addCleanup(self.win.close)
        QTest.qWait(700)

    js = PopupTest.js

    def click(self, x, y):
        QTest.mouseClick(self.win, Qt.MouseButton.LeftButton, Qt.KeyboardModifier.NoModifier, QPoint(int(x), int(y)))
        QTest.qWait(50)

    def test_upright_it_is_a_column_as_wide_as_the_panel(self):
        self.load(True)
        w, h = self.js('island.width'), self.js('island.height')
        self.assertEqual((w, self.js('island.px'), self.js('island.mode')), (44, 3, 'sessions-lean'))
        self.assertTrue(100 < h < 250, h)
        # Each critter answers where it stands, top to bottom, then the popup's button.
        top, seen = self.js('island.mapToItem(null, 0, 0).y'), []
        for y in range(int(top), int(top + h), 4):
            self.js('deckRoot.log = []')
            self.js('deckRoot.expanded = false')
            self.click(22, y)
            did = 'popup' if self.js('deckRoot.expanded') else ''.join(json.loads(self.js('JSON.stringify(deckRoot.log)')))
            if did and did not in seen:
                seen.append(did)
        self.assertEqual(seen, ['activate s0', 'activate s1', 'activate s2', 'popup'])
        self.assertEqual([x for x in self.warnings if 'IslandUi' in x and 'Error' in x], [])

    def test_upright_and_crowded_it_counts(self):
        self.load(True)
        self.js('deckRoot.sessions = Array.from({length: 9}, (_, i) => Object.assign({}, deckRoot.sessions[0], {sid: "n" + i, index: i + 1}))')
        QTest.qWait(700)
        self.assertEqual(self.js('island.mode'), 'counts')
        self.assertLessEqual(self.js('island.height'), 250)

    def test_flat_it_is_as_before(self):
        self.load(False)
        self.assertEqual((self.js('island.height'), self.js('island.px'), self.js('island.mode')), (44, 3, 'sessions'))
        self.assertTrue(120 < self.js('island.width') < 400, self.js('island.width'))


if __name__ == '__main__':
    unittest.main()
