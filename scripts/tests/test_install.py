from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from install import TOOLS, install, select


class Installation(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.prefix = Path(directory.name)
        self.bins = self.prefix / 'build'
        self.bins.mkdir()

    def build(self, version):
        for tool in TOOLS:
            path = self.bins / tool
            path.write_text(version)
            path.chmod(0o755)
        install(self.prefix, self.bins, version)

    def test_upgrade_rollback_and_corrupt_release(self):
        self.build('1.8.0')
        self.build('1.9.0')
        for tool in TOOLS:
            self.assertEqual((self.prefix / 'bin' / tool).read_text(), '1.9.0')
        select(self.prefix, '1.8.0')
        (self.prefix / 'versions/1.9.0/omega').write_text('corrupted')
        with self.assertRaises(ValueError):
            select(self.prefix, '1.9.0')
        self.assertEqual((self.prefix / 'bin/omega').read_text(), '1.8.0')
        with self.assertRaises(ValueError):
            select(self.prefix, '../outside')

    def test_never_replace_unrelated_directory(self):
        (self.prefix / 'bin').mkdir()
        with self.assertRaises(ValueError):
            self.build('1.9.0')
        self.assertFalse((self.prefix / 'bin').is_symlink())
