"""Query the CLI's supported account display. Emit only an email or a mode."""
import json
import os
import re
import subprocess
import sys
import threading


def mail(value):
    if isinstance(value, str) and len(value) <= 254 and re.fullmatch(r"[^@\s<>]+@[^@\s<>]+\.[^@\s<>]+", value):
        return value
    return None


def codex_account(exe):
    proc = subprocess.Popen([exe, 'app-server', '--listen', 'stdio://'], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding='utf8')
    timer = threading.Timer(10, proc.kill)
    timer.start()
    try:
        for obj in [dict(id=1, method='initialize', params={'clientInfo': {'name': 'inyon', 'version': '1'}}),
                    dict(method='initialized', params={}),
                    dict(id=2, method='account/read', params={'refreshToken': False})]:
            proc.stdin.write(json.dumps(dict(jsonrpc='2.0', **obj)) + '\n')
        proc.stdin.flush()
        for line in proc.stdout:
            reply = json.loads(line)
            if reply.get('id') == 2 and 'result' in reply:
                account = reply['result'].get('account')
                if not account or account.get('type') == 'apiKey':
                    return 'API based'
                return mail(account.get('email'))
    finally:
        timer.cancel()
        proc.stdin.close()
        try:
            proc.wait(timeout=.4)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        proc.stdout.close()


def status(agent, exe, pid):
    # Use only profile selectors and mode flags. Never forward full CLI
    # output, environment values, config contents or stderr.
    profile = {'claude':'CLAUDE_CONFIG_DIR', 'codex':'CODEX_HOME', 'antigravity':'GEMINI_CLI_HOME'}[agent]
    flags = {'claude': {'ANTHROPIC_API_KEY', 'ANTHROPIC_AUTH_TOKEN', 'CLAUDE_CODE_USE_BEDROCK',
                        'CLAUDE_CODE_USE_VERTEX', 'CLAUDE_CODE_USE_FOUNDRY'},
             'codex': set(), 'antigravity': {'GEMINI_API_KEY'}}[agent]
    for entry in process_entries(pid):
        key, sep, value = entry.partition('=')
        if sep and key.upper() == profile and os.path.isabs(value):
            os.environ[profile] = value
        if sep and key.upper() in flags and value.lower() not in ('', '0', 'false'):
            return 'API based'
    if agent == 'codex':
        return codex_account(exe)
    args = ['auth','status','--json'] if agent == 'claude' else ['login','--status']
    res = subprocess.run([exe, *args], stdin=subprocess.DEVNULL, capture_output=True,
                         encoding='utf8', errors='replace', timeout=9)
    if agent == 'claude':
        result = json.loads(res.stdout)
        if result.get('loggedIn') is False or result.get('authMethod') in ('api_key', 'apiKey', 'none'):
            return 'API based'
        return mail(result.get('email'))
    output = re.sub(r'\x1b\[[0-9;]*m', '', res.stdout + '\n' + res.stderr)
    m = re.search(r'(?im)^\s*Signed in as\s+(\S+)', output)
    if m and res.returncode == 0:
        return mail(m.group(1))
    if re.search(r'(?i)not signed in|using an API key', output):
        return 'API based'
    return None


if __name__ == '__main__':
    try:
        data = json.loads(sys.argv[1])
        print(json.dumps(status(data['agent'], data['exe'], data['pid'])))
    except Exception:
        print('null')
