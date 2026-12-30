import os
import json
import shlex
import shutil
import tempfile
from pathlib import Path
import subprocess
import sys
import time
import unittest
from process_environment import fork_variables, selected, process_proxies, process_start, process_executable


class EnvironmentTest(unittest.TestCase):
    def test_allowlist_preserves_values_and_excludes_other_environment(self):
        self.assertEqual(selected(['https_proxy=http://localhost/a=b', 'NO_PROXY=localhost,::1', 'PATH=/bin', 'API_KEY=private']),
                         {'https_proxy': 'http://localhost/a=b', 'no_proxy' if os.name == 'nt' else 'NO_PROXY': 'localhost,::1'})

    def test_child_variables_are_local_and_keep_literal_values(self):
        values = ['TMUX_PANE=%44', 'CODEX_THREAD_ID=old', 'SSH_AUTH_SOCK=/tmp/test',
                  'MY_API_KEY=sensitive', 'INYON_TOKEN=temporary', 'OLDPWD=/old', 'LD_PRELOAD=unsafe',
                  'PATH=/test path:/bin', 'VIRTUAL_ENV=/test path', 'https_proxy=http://localhost:1234',
                  'TRIP_NAME=San Diego $(echo nope)\nDay=one', 'EMPTY=']
        self.assertEqual(fork_variables(values), dict(x.split('=', 1) for x in values[-5:]))
        self.assertEqual(list(selected(values)), ['https_proxy'])

    @unittest.skipUnless(os.name != 'nt' and shutil.which('tmux'), 'requires tmux')
    def test_new_pane_inherits_session_and_foreground_values(self):
        here = Path(__file__).parent
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            socket = str(root / 'test.sock')
            tmux = shutil.which('tmux')
            wrapper = root / 'tmux'
            wrapper.write_text('#!/bin/sh\nexec ' + shlex.quote(tmux) + ' -S ' + shlex.quote(socket) + ' "$@"\n')
            wrapper.chmod(0o700)
            env = dict(os.environ, PATH=str(root) + ':' + os.environ['PATH'], SHELL='/bin/sh')
            env.pop('TMUX', None)
            def ctl(*args):
                return subprocess.check_output([str(wrapper), *args], env=env, text=True).strip()
            source = ctl('-f', '/dev/null', 'new-session', '-d', '-P', '-F', '#{pane_id}', '-s', 'walk')
            try:
                ctl('set-environment', '-t', source, 'SD_WALK', 'La Jolla Cove')
                value = 'San Diego $(false) "walk"'
                child = subprocess.Popen([sys.executable, '-c', 'import time;time.sleep(15)'], env=dict(env, SD_TRIP=value))
                try:
                    check = "import os,json;open('result','w').write(json.dumps([os.getenv(x) for x in ('SD_TRIP','SD_WALK','TMUX_PANE')]))"
                    request = dict(line=shlex.quote(sys.executable)+' -c '+shlex.quote(check),
                                   name='walk_fork', source=source, pid=child.pid, cwd=tmp)
                    helper = (here / 'process_environment.py').read_text().split('if __name__')[0]
                    script = 'REQUEST='+repr(request)+'\nENV_HELPER='+repr(helper)+'\nexec(ENV_HELPER)\n'+(here / 'fork_launch.py').read_text()
                    pane = subprocess.check_output([sys.executable, '-'], input=script, text=True, env=env).strip()
                    self.assertNotEqual(pane, source)
                    for _ in range(40):
                        if (root / 'result').exists(): break
                        time.sleep(.05)
                    self.assertEqual(json.loads((root / 'result').read_text()), [value, 'La Jolla Cove', pane])
                finally:
                    child.terminate()
                    child.wait()
            finally:
                ctl('kill-server')

    def test_reads_proxies_from_another_process_on_this_platform(self):
        env = os.environ.copy()
        env['http_proxy'] = 'http://127.0.0.1:12345'
        env['NO_PROXY'] = 'localhost,127.0.0.1'
        child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(10)'], env=env)
        try:
            time.sleep(.2)
            found = {k.lower(): v for k, v in process_proxies(child.pid).items()}
            self.assertEqual(found['http_proxy'], env['http_proxy'])
            self.assertEqual(found['no_proxy'], env['NO_PROXY'])
            self.assertTrue(set(found).issubset({'http_proxy', 'https_proxy', 'all_proxy', 'no_proxy'}))
            start = process_start(child.pid)
            self.assertTrue(start)
            self.assertEqual(process_start(child.pid), start)
            if os.name == 'nt' or sys.platform.startswith('linux'):
                self.assertTrue(os.path.samefile(process_executable(child.pid), sys.executable))
        finally:
            child.terminate()
            child.wait()


if __name__ == '__main__':
    unittest.main()
