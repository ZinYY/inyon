"""One SSH call for tmux creation, shell readiness and launch (POSIX only)."""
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
    time.sleep(.12)
    tmux('send-keys', '-t', pane, 'Enter')
    return pane


if __name__ == '__main__':
    try:
        print(launch_child(json.load(sys.stdin)))
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        print(str(error) if isinstance(error, ValueError) else 'Cannot launch the new terminal. Check tmux.', file=sys.stderr)
        sys.exit(1)
