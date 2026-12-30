"""One SSH call for tmux or PSmux creation, shell readiness and launch."""
import re
import os
import shlex
import tempfile
import subprocess
import sys
import time
import uuid


def launch_child(request):
    def tmux(*args):
        return subprocess.run(['tmux', *args], stdin=subprocess.DEVNULL, capture_output=True,
                              text=True, timeout=4, check=True).stdout.rstrip()

    name = re.sub('[.:#]', '-', request['name'])
    if any(ord(c) < 32 for c in request['line']):
        raise ValueError('Invalid launch command')
    # Start the CLI directly, avoiding the shell startup and paste race.
    # The private launcher holds code and argv, never environment values.
    # tmux supplies a fresh tty and pane IDs. Leave a shell on CLI exit.
    pid = request['pid']
    stamp = process_start(pid)
    if not pid or not stamp:
        raise ValueError('The source process changed before launch.')
    args = shlex.split(request['line'])
    if not args or not (os.path.isabs(args[0]) or args[0] in ('codex', 'claude', 'agy')):
        raise ValueError('Cannot determine the executable for this fork.')
    with tempfile.TemporaryDirectory(prefix='inyon-launch-', dir='/tmp') as tmp:
        script = os.path.join(tmp, 'launch.py')
        with open(script, 'w', encoding='utf8') as out:
            out.write(ENV_HELPER)
            out.write('\nsource_pid, stamp, source_pane, args = ' +
                      repr((pid, stamp, request['source'], args)) + '\n')
            out.write("""
try:
    child_env = fork_environment(source_pid, source_pane)
    if process_start(source_pid) != stamp:
        raise ValueError('source changed')
    os.environ.update(child_env)
except Exception:
    sys.exit('Source environment changed. Check the original terminal.')
os.unlink(__file__)
os.execv('/bin/sh', ['sh', '-c', '"$@"; exec "$SHELL" -l', 'inyon', *args])
""")
        launch = shlex.quote(sys.executable) + ' -I -S ' + shlex.quote(script)
        launch = 'exec ' + launch
        for number in range(1, 1001):
            candidate = name if number == 1 else name + '-' + str(number)
            try:
                pane = tmux('new-session', '-d', '-P', '-F', '#{pane_id}', '-c', request['cwd'],
                            '-s', candidate, '/bin/sh', '-c', launch)
                break
            except subprocess.CalledProcessError as error:
                if 'duplicate session' not in error.stderr:
                    raise
        else:
            raise ValueError('No free fork name')
        if not re.fullmatch('%[0-9]+', pane) or pane == request['source']:
            raise ValueError('Could not verify the new pane')
        deadline = time.monotonic() + 4
        while os.path.exists(script):
            if time.monotonic() >= deadline:
                raise ValueError('Check the source environment and the new terminal in ' + candidate)
            time.sleep(.025)
    # This only times the first inventory. Never trust the screen as proof
    # of identity: the Hub still checks the native ID, PID and live reader.
    kind, child = request.get('kind'), request.get('child')
    if kind == 'codex' and child:
        until = time.monotonic() + 1.25
        for delay in (.12, .12, .16, .20, .25, .30):
            if time.monotonic() >= until:
                break
            time.sleep(delay)
            try:
                lines = tmux('capture-pane', '-p', '-t', pane).splitlines()
            except (OSError, subprocess.SubprocessError, UnicodeError):
                break  # Already launched. Let normal discovery decide.
            if any(line.strip().startswith((child + ' · ', 'Error:')) for line in lines[-8:]):
                break
    else:
        time.sleep(.12)
    return pane


def launch_psmux(request):
    """PSmux uses one server per session. Always address both IDs."""
    def run(*args, check=True, env=None):
        p = subprocess.run(['psmux.exe', *args], capture_output=True,
                           encoding='utf-8', errors='replace', timeout=8, env=env)
        if check and p.returncode:
            raise ValueError('PSmux command failed. Check the new session before retrying.')
        return p.stdout.strip()

    line = request['line']
    if any(ord(c)<32 for c in line):
        raise ValueError('Invalid launch command')
    name = re.sub('[.:#]', '-', request['name'])
    taken = {s.casefold() for s in run('list-sessions', '-F', '#{session_name}').splitlines()}
    candidate = next((name if i==1 else f'{name}-{i}' for i in range(1,1001)
                      if (name if i==1 else f'{name}-{i}').casefold() not in taken), None)
    if not candidate:
        raise ValueError('No free PSmux session name')
    # Each PSmux session starts its own server. Pass the environment to
    # that server only, never through PowerShell input or the Hub.
    pid = request['pid']
    stamp = process_start(pid)
    env = os.environ.copy()
    env.update(fork_environment(pid, '$' + request['source'][1:].split('.')[0], True))
    if not pid or process_start(pid) != stamp:
        raise ValueError('The source process changed before launch.')
    raw = run('new-session','-d','-s',candidate,'-c',request['cwd'],'-P','-F','#{session_id}:#{pane_id}',env=env)
    ids = re.fullmatch(r'\$(\d+):%(\d+)',raw)
    if not ids:
        raise ValueError('Could not confirm the new PSmux pane. Check ' + candidate)
    pane = '%' + ids[1] + '.' + ids[2]
    target = '$' + ids[1] + ':.%' + ids[2]
    if pane == request['source']:
        raise ValueError('PSmux returned the original pane')
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        time.sleep(.12)
        frame = run('capture-pane','-p','-t',target,check=False)
        if frame.endswith(('>', '$', '%', '#', '❯')):
            break
    else:
        raise ValueError('Check the PowerShell prompt in ' + candidate)
    if run('list-panes','-t','$'+ids[1],'-F','#{session_name}|#{session_id}:#{pane_id}') != candidate+'|'+raw:
        raise ValueError('The new PSmux pane changed')
    buf = 'inyon-' + uuid.uuid4().hex
    with tempfile.TemporaryDirectory(prefix='inyon-launch-') as tmp:
        f = os.path.join(tmp, 'input')
        with open(f,'wb') as stream:
            stream.write(line.encode('utf-8'))
        run('-t',target,'load-buffer','-b',buf,f)
        try:
            run('paste-buffer','-d','-p','-b',buf,'-t',target)
        except Exception:
            run('-t',target,'delete-buffer','-b',buf,check=False)
            raise
    time.sleep(.18)
    run('send-keys','-t',target,'Enter')
    return pane


if __name__ == '__main__':
    try:
        request = REQUEST
        print(launch_psmux(request) if request.get('psmux') else launch_child(request))
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        print(str(error) if isinstance(error, ValueError) else 'Cannot launch the new terminal. Check tmux.', file=sys.stderr)
        sys.exit(1)
