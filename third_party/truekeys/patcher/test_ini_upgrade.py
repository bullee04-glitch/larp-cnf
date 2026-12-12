"""Tests for ini_upgrade.py against the real defaults (python3 -m unittest discover patcher)."""
import os, shutil, tempfile, unittest

import ini_upgrade as up

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PREVIOUS = os.path.join(ROOT, 'config', 'previous')
NEW = up.read(os.path.join(ROOT, 'config', 'truekeys.ini'))
FIRST = up.read(os.path.join(PREVIOUS, sorted(os.listdir(PREVIOUS))[0]))


def bindings(text, section):
    return up.by_name(up.parse(text))[section].entries()


class Upgrade(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.ini = os.path.join(self.dir, 'truekeys.ini')

    def tearDown(self):
        shutil.rmtree(self.dir)

    def run_upgrade(self, text):
        with open(self.ini, 'w', encoding='utf-8') as f:
            f.write(text)
        said = []
        result = up.upgrade(self.ini, NEW, PREVIOUS, say=said.append)
        return result, up.read(self.ini), said

    def test_untouched_old_default_becomes_the_new_one(self):
        result, text, _ = self.run_upgrade(FIRST)
        self.assertEqual(result, 'upgraded')
        self.assertEqual(text, NEW)
        self.assertTrue(os.path.exists(self.ini + '.before-1'))

    def test_users_changes_stay_and_new_bindings_arrive(self):
        old = FIRST.replace('tap_ms = 120', 'tap_ms = 90', 1)
        old = old.replace('\n[foot]\n', '\n[foot]\nF5 = JUMP   # mine\n', 1)
        result, text, said = self.run_upgrade(old)
        self.assertEqual(result, 'upgraded')
        self.assertIn(('tap_ms', '90'), bindings(text, 'options'))
        self.assertNotIn(('tap_ms', '120'), bindings(text, 'options'))
        self.assertIn('F5 = JUMP   # mine', text)
        self.assertIn(('Q', 'toggle:key:F15 toggle:layer:radio'), bindings(text, 'vehicle'))
        self.assertIn('[radio : -]', text)
        self.assertTrue(any('tap_ms' in s for s in said), said)

    def test_a_key_the_user_removed_stays_removed(self):
        lines = [l for l in FIRST.splitlines(keepends=True) if not l.startswith('Mouse3 = key:C')]
        self.assertNotEqual(len(lines), len(FIRST.splitlines(keepends=True)))
        _, text, _ = self.run_upgrade(''.join(lines))
        self.assertNotIn('Mouse3', [k for k, _ in bindings(text, 'foot')])

    def test_current_file_is_left_alone(self):
        result, text, _ = self.run_upgrade(NEW)
        self.assertEqual(result, 'current')
        self.assertEqual(text, NEW)
        self.assertFalse(os.path.exists(self.ini + '.before-1'))

    def test_a_section_of_the_users_own_is_kept(self):
        _, text, _ = self.run_upgrade(FIRST + '\n[mine : -]\nK = JUMP\n')
        self.assertIn('[mine : -]', text)
        self.assertIn(('K', 'JUMP'), bindings(text, 'mine'))


if __name__ == '__main__':
    unittest.main()
