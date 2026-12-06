"""Exercise the inventory shell against live and recently closed pane records."""
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest


class ProbeTest(unittest.TestCase):
    def test_job_control_snapshot_is_bounded_to_pane_trees(self):
        source = Path(__file__).with_name('tmux.rs').read_text()
        section = source.split('echo "@@PSJOBS"', 1)[1].split('echo "@@CODEX"', 1)[0]
        rows = '30 10 30 30 Sl+\n20 10 20 30 Tl\n10 1 10 30 Ss\n99 1 99 99 Sl+\n'
        for os_name in ['Linux', 'Darwin', 'Windows_NT']:
            script = f'''inyon_roots=10
uname() {{ echo {os_name}; }}
ps() {{ cat <<'ROWS'
{rows}ROWS
}}
{section}'''
            result = subprocess.run(['/bin/sh', '-c', script], capture_output=True, text=True, check=True)
            expected = ['30 30 30 Sl+', '20 20 30 Tl', '10 10 30 Ss'] if os_name != 'Windows_NT' else []
            self.assertEqual(result.stdout.splitlines(), expected)

    def test_only_live_status_is_read_and_one_pane_inventory_is_used(self):
        source = Path(__file__).with_name('tmux.rs').read_text()
        probe = re.search(r'pub const PROBE: &str = r#"(.*?)"#;', source, re.S).group(1)
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            bin_dir = home / '.local/bin'
            bin_dir.mkdir(parents=True)
            status = home / '.inyon/status'
            status.mkdir(parents=True)
            (home / '.inyon/machine-kind').write_text('Linux||||1|0||\n')
            (home / '.inyon/.copilot-signed-in').write_text('0\n')
            (status / '3.1.json').write_text('{"live":true}')
            (status / '9.1.json').write_text('{"closed":true}')
            fields = ['$3', 'San Diego', '0', '@3.1', '0', 'walk', '1', '0', '%3.1', '0', '1', '123', 'claude', tmp, 'walk', '120', '35', '0', '120', '35']
            row = '\x1f'.join(fields)
            tmux = bin_dir / 'tmux'
            tmux.write_text('#!/bin/sh\ncase "$1" in\nlist-panes) echo call >> "$HOME/calls"; cat "$HOME/row";;\nlist-clients) :;;\nesac\n')
            tmux.chmod(0o755)
            (home / 'row').write_text(row + '\n')
            # Do not inspect unrelated local processes or start an installed CLI.
            for name in ['pgrep', 'node']:
                p = bin_dir / name
                p.write_text('#!/bin/sh\nexit 1\n')
                p.chmod(0o755)
            # tmux 3.4 escapes separators and backslashes; newer versions do not.
            for count, encoded in enumerate([row, row.replace('San Diego', r'San\037Diego').replace('\\', '\\\\').replace('\x1f', r'\037')], 1):
                (home / 'row').write_text(encoded + '\n')
                env = dict(os.environ, HOME=tmp)
                result = subprocess.run(['/bin/sh', '-c', probe], env=env, capture_output=True, text=True, timeout=20, check=True)
                self.assertEqual((home / 'calls').read_text().count('call\n'), count)
                self.assertIn(encoded, result.stdout)
                records = result.stdout.split('@@STATUS\n', 1)[1].split('@@END', 1)[0]
                self.assertIn('3.1 ', records)
                self.assertIn('{"live":true}', records)
                self.assertNotIn('closed', records)
                self.assertTrue((status / '9.1.json').exists(), 'recent closed records are retained on disk')


if __name__ == '__main__':
    unittest.main()
