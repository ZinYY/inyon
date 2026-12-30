"""Local fork environment and a proxy-only probe on Linux, macOS and Windows.

Only the proxy allowlist can be emitted by the standalone probe.
"""
import ctypes
import json
import os
from pathlib import Path
import struct
import subprocess
import sys

NAMES = {'http_proxy', 'https_proxy', 'all_proxy', 'no_proxy'}


def selected(entries):
    out = {}
    for entry in entries:
        key, sep, value = entry.partition('=')
        if os.name == 'nt':
            key = key.lower()  # Windows environment names are case-insensitive.
        if sep and key.lower() in NAMES and key in (key.lower(), key.upper()):
            out[key] = value
    return out


def darwin_environment(pid):
    # KERN_PROCARGS2 gives argv and the environment as separate NUL-terminated strings.
    libc = ctypes.CDLL(None, use_errno=True)
    mib = (ctypes.c_int * 3)(1, 49, pid)
    size = ctypes.c_size_t(1024 * 1024)
    buf = ctypes.create_string_buffer(size.value)
    if libc.sysctl(mib, 3, buf, ctypes.byref(size), None, 0) != 0:
        raise OSError(ctypes.get_errno(), 'Cannot read process arguments')
    data = buf.raw[:size.value]
    argc = struct.unpack_from('i', data)[0]
    pos = data.index(b'\0', 4) + 1  # executable path, then padding
    while pos < len(data) and data[pos] == 0:
        pos += 1
    for _ in range(argc):
        pos = data.index(b'\0', pos) + 1
    return data[pos:].decode('utf-8', errors='replace').split('\0')


def windows_environment(pid):
    from ctypes import wintypes
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    nt = ctypes.WinDLL('ntdll')
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.ReadProcessMemory.argtypes = [wintypes.HANDLE, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_size_t)]
    nt.NtQueryInformationProcess.argtypes = [wintypes.HANDLE, wintypes.ULONG, ctypes.c_void_p, wintypes.ULONG, ctypes.c_void_p]
    nt.NtQueryInformationProcess.restype = wintypes.LONG
    handle = kernel.OpenProcess(0x410, False, pid)  # query information + read memory
    if not handle:
        raise OSError('Cannot open process')
    try:
        def read(address, count):
            buf = ctypes.create_string_buffer(count)
            done = ctypes.c_size_t()
            kernel.ReadProcessMemory(handle, address, buf, count, ctypes.byref(done))
            if not done.value:
                raise OSError('Cannot read process memory')
            return buf.raw[:done.value]
        info = (ctypes.c_void_p * 6)()
        if nt.NtQueryInformationProcess(handle, 0, info, ctypes.sizeof(info), None) != 0:
            raise OSError('Cannot read process information')
        pointer_size = ctypes.sizeof(ctypes.c_void_p)
        peb = info[1]
        if pointer_size == 8:
            wow = ctypes.c_void_p()
            if nt.NtQueryInformationProcess(handle, 26, ctypes.byref(wow), ctypes.sizeof(wow), None) == 0 and wow.value:
                peb, pointer_size = wow.value, 4
        pointer = lambda address: int.from_bytes(read(address, pointer_size), 'little')
        params = pointer(peb + (0x20 if pointer_size == 8 else 0x10))
        environment = pointer(params + (0x80 if pointer_size == 8 else 0x48))
        data = b''
        while len(data) < 1024 * 1024:
            address = environment + len(data)
            data += read(address, min(256, 4096 - address % 4096))
            end = next((i for i in range(max(0, len(data) - 260) // 2 * 2, len(data) - 3, 2) if data[i:i + 4] == b'\0\0\0\0'), None)
            if end is not None:
                return data[:end].decode('utf-16-le', errors='replace').split('\0')
        raise OSError('Environment too large')
    finally:
        kernel.CloseHandle(handle)


def process_entries(pid):
    if sys.platform == 'darwin':
        entries = darwin_environment(pid)
    elif os.name == 'nt':
        entries = windows_environment(pid)
    else:
        entries = Path(f'/proc/{pid}/environ').read_bytes().decode('utf-8', errors='replace').split('\0')
    return entries


def process_proxies(pid):
    return selected(process_entries(pid))


def fork_variables(entries):
    """Local to this computer. Don't copy terminal identity or another agent's IPC."""
    import re
    skip = set("""HOME USERPROFILE PWD OLDPWD SHLVL SHELL TERM COLORTERM STY WINDOW
        DISPLAY XAUTHORITY GPG_AGENT_INFO KRB5CCNAME SESSIONNAME LOGNAME USER USERNAME
        TERM_PROGRAM TERM_PROGRAM_VERSION BASH_ENV ENV ZDOTDIR PROMPT_COMMAND
        TMP TEMP TMPDIR _ SECURITYSESSIONID XPC_SERVICE_NAME XPC_FLAGS __CF_USER_TEXT_ENCODING
        CLAUDECODE CLAUDE_CODE_ENTRYPOINT CLAUDE_CODE_SESSION_ID CODEX_THREAD_ID CODEX_SHELL
        CODEX_INTERNAL_ORIGINATOR_OVERRIDE AGY_SESSION_ID""".split())
    out = {}
    for entry in entries:
        k, sep, v = entry.partition('=')
        name = k.upper()
        if not sep or not re.fullmatch('[A-Za-z_][A-Za-z_0-9]*', k) or name in skip:
            continue
        if name.startswith(('TMUX', 'PSMUX', 'INYON_', 'TETHER_', 'SSH_', 'BASH_FUNC_', 'DYLD_', 'LD_', 'VSCODE_', 'ITERM_', 'CLAUDE_CODE_SSE_', 'CODEX_APP_SERVER_')):
            continue
        if re.search('TOKEN|SECRET|CREDENTIAL|PASSWORD|PRIVATE_KEY|API_KEY|APIKEY|COOKIE|AUTH_|_SOCK|_SESSION_ID|_PID$', name):
            continue
        if '\ufffd' not in v and '\x00' not in v:
            out[k] = v
    return out


def fork_environment(pid, pane, windows=False):
    """The foreground CLI's exported values take precedence over the tmux session."""
    out = {}
    if pane:
        args = ['psmux.exe' if windows else 'tmux', 'show-environment', '-t', pane]
        session = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, timeout=4)
        if session.returncode == 0:
            out.update(fork_variables(session.stdout.decode('utf8', errors='replace').splitlines()))
    if pid:
        out.update(fork_variables(process_entries(int(pid))))
    return out


def process_start(pid):
    """The platform start token Claude writes in its PID record; guards PID reuse."""
    if sys.platform == 'darwin':
        env = dict(os.environ, TZ='UTC', LC_ALL='C')
        return ' '.join(subprocess.check_output(['ps', '-p', str(pid), '-o', 'lstart='], env=env, text=True, timeout=2).split())
    if os.name != 'nt':
        return Path(f'/proc/{pid}/stat').read_text().rsplit(') ', 1)[1].split()[19]
    from ctypes import wintypes
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.GetProcessTimes.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4
    handle = kernel.OpenProcess(0x1000, False, pid)
    if not handle:
        raise OSError('Cannot open process')
    try:
        times = [wintypes.FILETIME() for _ in range(4)]
        if not kernel.GetProcessTimes(handle, *(ctypes.byref(t) for t in times)):
            raise OSError('Cannot read process start')
        return str((times[0].dwHighDateTime << 32) | times[0].dwLowDateTime)
    finally:
        kernel.CloseHandle(handle)


def process_executable(pid):
    """Read the running image path, without relying on a new shell's PATH."""
    if os.name != 'nt':
        return str(Path(f'/proc/{pid}/exe').resolve(strict=True))
    from ctypes import wintypes
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.QueryFullProcessImageNameW.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD)]
    handle = kernel.OpenProcess(0x1000, False, pid)
    if not handle:
        raise OSError('Cannot open process')
    try:
        buf = ctypes.create_unicode_buffer(32768)
        size = wintypes.DWORD(len(buf))
        if not kernel.QueryFullProcessImageNameW(handle, 0, buf, ctypes.byref(size)):
            raise OSError('Cannot read process executable')
        return buf.value
    finally:
        kernel.CloseHandle(handle)


if __name__ == '__main__':
    try:
        pid = int(sys.argv[1])
        mode = sys.argv[2:]
        print(process_executable(pid) if mode == ['executable'] else process_start(pid) if mode == ['start'] else json.dumps(process_proxies(pid)))
    except (OSError, ValueError, IndexError, subprocess.SubprocessError):
        print('' if sys.argv[2:] in (['start'], ['executable']) else '{}')
