import hashlib
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).with_name('fork_release.py')
ASSETS = {
    'windows-x86_64': 'herdr-core-windows-x86_64.zip',
    'linux-x86_64': 'herdr-core-linux-x86_64.tar.gz',
}


class ForkReleaseTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)
        self.cargo = self.root / 'crates/herdr-core/Cargo.toml'
        self.lock = self.root / 'Cargo.lock'
        api = self.root / 'crates/herdr-core/src/api.rs'
        api.parent.mkdir(parents=True)
        self.cargo.write_text('[package]\nname = "herdr-core"\nversion = "0.1.21"\n')
        self.lock.write_text('[[package]]\nname = "herdr-core"\nversion = "0.1.21"\n')
        api.write_text('pub const GENERATION: u32 = 1;\n')
        self.dist = self.root / 'dist'
        self.dist.mkdir()
        self.manifest = self.dist / 'manifest.json'
        self.digests = {}
        for target, name in ASSETS.items():
            contents = target.encode()
            digest = hashlib.sha256(contents).hexdigest()
            self.digests[target] = digest
            (self.dist / name).write_bytes(contents)
            (self.dist / f'{name}.sha256').write_text(f'{digest}  dist/{name}\n')

    def run_release(self, mode, **kwargs):
        return subprocess.run([sys.executable, str(SCRIPT), mode, str(self.root), '18', '2'], **kwargs)

    def test_build_version_and_manifest_refer_to_the_same_immutable_release(self):
        self.run_release('version', check=True)
        self.assertIn('version = "0.1.21-fork.18.2"', self.cargo.read_text())
        self.assertIn('version = "0.1.21-fork.18.2"', self.lock.read_text())
        self.run_release('manifest', check=True)
        m = json.loads(self.manifest.read_text())
        self.assertEqual(m['version'], '0.1.21-fork.18.2')
        self.assertEqual(m['generation'], 1)
        self.assertEqual(set(m['targets']), set(ASSETS))
        for target, name in ASSETS.items():
            self.assertEqual(m['targets'][target]['url'], f'https://github.com/alexshpunt/herdr-core/releases/download/fork-18-2/{name}')
            self.assertEqual(m['targets'][target]['sha256'], self.digests[target])

    def test_corrupt_artifact_cannot_produce_a_manifest(self):
        for target, name in ASSETS.items():
            with self.subTest(target=target):
                archive = self.dist / name
                original = archive.read_bytes()
                archive.write_bytes(b'corrupt archive')
                try:
                    result = self.run_release('manifest', capture_output=True, text=True)
                    self.assertFalse(self.manifest.exists())
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(f'Checksum mismatch: {name}', result.stderr)
                finally:
                    archive.write_bytes(original)


if __name__ == '__main__':
    unittest.main()
