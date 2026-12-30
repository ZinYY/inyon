"""One SSH call for tmux or PSmux creation, shell readiness and launch."""
import json
import re
import subprocess
import sys
import time
import uuid


def launch_child(request):
    def tmux(*args, payload=None):
        return subprocess.run(['tmux', *args], input=payload, capture_output=True,
                              text=True, timeout=4, check=True).stdout.rstrip()

    name = re.sub('[.:#]', '-', request['name'])
    if any(ord(c) < 32 for c in request['line']):
        raise ValueError('Invalid launch command')
    # One atomic creation per name. A collision never attaches to the existing pane.
    for number in range(1, 1001):
        candidate = name if number == 1 else name + '-' + str(number)
        try:
            pane = tmux('new-session', '-d', '-P', '-F', '#{pane_id}', '-c', request['cwd'], '-s', candidate)
            break
        except subprocess.CalledProcessError as error:
            if 'duplicate session' not in error.stderr:
                raise
    else:
        raise ValueError('No free fork name')
    if not re.fullmatch('%[0-9]+', pane) or pane == request['source']:
        raise ValueError('Could not verify the new pane')
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        time.sleep(.08)
        screen = tmux('capture-pane', '-p', '-t', pane)
        if re.search(r'(?:[$%#>❯➜»]|╰─)$', screen):
            break
    else:
        raise ValueError('Check the shell prompt in ' + candidate)
    # The command can include proxy settings. Pass it through a private
    # short-lived tmux buffer, never as process arguments.
    buffer = 'inyon-' + uuid.uuid4().hex
    tmux('load-buffer', '-b', buffer, '-', payload=request['line'])
    try:
        tmux('paste-buffer', '-d', '-b', buffer, '-t', pane)
    except Exception:
        tmux('delete-buffer', '-b', buffer)
        raise
    time.sleep(.06)
    tmux('send-keys', '-t', pane, 'Enter')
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
    import os
    import tempfile

    def run(*args, check=True):
        p = subprocess.run(['psmux.exe', *args], capture_output=True,
                           encoding='utf-8', errors='replace', timeout=8)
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
    raw = run('new-session','-d','-s',candidate,'-c',request['cwd'],'-P','-F','#{session_id}:#{pane_id}')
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
        request = json.load(sys.stdin)
        print(launch_psmux(request) if request.get('psmux') else launch_child(request))
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        print(str(error) if isinstance(error, ValueError) else 'Cannot launch the new terminal. Check tmux.', file=sys.stderr)
        sys.exit(1)
