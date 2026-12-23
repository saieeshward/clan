#!/usr/bin/env python3
"""End-to-end test of `clan sync` together with Python clansync, on one machine.

Two `clan sync run` daemons (members ra and rb) and one Python clansync daemon
(member py) share one session, with a local bare repository standing in for
GitHub, real processes and real iroh (QUIC) links over 127.0.0.1.

    python3 crates/clan-cli/tests/sync_e2e.py [--keep]

Environment:
    CLAN          the clan binary to test (default: target/debug/clan of this repo)
    CLANSYNC_PY   Python clansync (default: /home/shrey/clan-sync/tool/clansync.py),
                  run with `uv run --script` (uv must already have iroh==2.0.0 cached;
                  UV_OFFLINE=1 is set so it never downloads)
    E2E_STRACE=1  also record every network system call of every process with strace
                  and fail on any destination outside this machine

Nothing here needs the internet. The Rust side runs with CLANSYNC_LOCAL=1 (no
relays, no DNS or pkarr address lookup, no port mapping) and finds peers through a
peers file. Python clansync has no such switch and is run unmodified: it gets a relay
URL and HTTP(S) proxies on a closed localhost port, and a test-only sitecustomize
that swaps iroh's n0 preset (relays, DNS and pkarr lookup) for its minimal one
(set E2E_PY_N0=1 to keep n0: Python's join then sends one DNS query for the
inviter). Port mapping cannot be turned off from outside clansync.py, so the Python
daemon still probes the LAN router (UPnP/NAT-PMP); E2E_STRACE reports that.
Python must never dial (without lookup it could not find the peer), so the test
gives it the highest key: "the lower key dials".
"""
import hashlib, json, os, re, secrets, shutil, signal, socket, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, '..', '..', '..'))
CLAN = os.path.abspath(os.environ.get('CLAN', os.path.join(REPO, 'target', 'debug', 'clan')))
PYTOOL = os.environ.get('CLANSYNC_PY', '/home/shrey/clan-sync/tool/clansync.py')
KEEP = '--keep' in sys.argv
STRACE = os.environ.get('E2E_STRACE') == '1'


def free_port(kind=socket.SOCK_DGRAM):
    s = socket.socket(socket.AF_INET, kind)
    s.bind(('127.0.0.1', 0))
    p = s.getsockname()[1]
    s.close()
    return p


DEAD = free_port(socket.SOCK_STREAM)                       # nothing listens here
BASE_ENV = dict(os.environ, PYTHONUNBUFFERED='1', PYTHONDONTWRITEBYTECODE='1', GIT_CONFIG_GLOBAL='/dev/null',
                GIT_CONFIG_NOSYSTEM='1', UV_OFFLINE='1', CLAN_NO_HINTS='1',
                HTTP_PROXY=f'http://127.0.0.1:{DEAD}', HTTPS_PROXY=f'http://127.0.0.1:{DEAD}', ALL_PROXY=f'http://127.0.0.1:{DEAD}',
                http_proxy=f'http://127.0.0.1:{DEAD}', https_proxy=f'http://127.0.0.1:{DEAD}', all_proxy=f'http://127.0.0.1:{DEAD}',
                NO_PROXY='127.0.0.1,localhost,::1', no_proxy='127.0.0.1,localhost,::1')
BASE_ENV.pop('CLANSYNC_RELAY_URL', None)
# A clan banner on first run would land in the logs; point its config dir somewhere private.
BASE_ENV['XDG_CONFIG_HOME'] = tempfile.mkdtemp(prefix='clan-sync-e2e-cfg-')
open_marker = os.path.join(BASE_ENV['XDG_CONFIG_HOME'], 'clan')
os.makedirs(open_marker, exist_ok=True)
open(os.path.join(open_marker, 'welcomed'), 'w').write('x')

# ---------------------------------------------------------------- ed25519 public keys, RFC 8032, to order members' keys
P = 2 ** 255 - 19
D = -121665 * pow(121666, P - 2, P) % P
SQRT_M1 = pow(2, (P - 1) // 4, P)


def _x(y):
    xx = (y * y - 1) * pow(D * y * y + 1, P - 2, P)
    x = pow(xx, (P + 3) // 8, P)
    if (x * x - xx) % P:
        x = x * SQRT_M1 % P
    return P - x if x % 2 else x


_BY = 4 * pow(5, P - 2, P) % P
_B = (_x(_BY), _BY)


def _add(a, b):
    (x1, y1), (x2, y2) = a, b
    t = D * x1 * x2 * y1 * y2
    return ((x1 * y2 + x2 * y1) * pow(1 + t, P - 2, P) % P, (y1 * y2 + x1 * x2) * pow(1 - t, P - 2, P) % P)


def public_key(seed):
    h = hashlib.sha512(seed).digest()
    a = int.from_bytes(h[:32], 'little')
    a = (a & ((1 << 254) - 8)) | (1 << 254)
    q, r = _B, (0, 1)
    while a:
        if a & 1:
            r = _add(r, q)
        q, a = _add(q, q), a >> 1
    x, y = r
    return (y | ((x & 1) << 255)).to_bytes(32, 'little').hex()


assert public_key(bytes([1] * 32)) == '8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c'


# ---------------------------------------------------------------- the team
def sh(cwd, *a, check=True, env=None, timeout=120):
    r = subprocess.run(a, cwd=cwd, env=env or BASE_ENV, capture_output=True, text=True, timeout=timeout)
    if check and r.returncode:
        raise AssertionError(f'{a} in {cwd}: {r.stdout}{r.stderr}')
    return (r.stdout + r.stderr).strip()


class Team:
    RUST, PY = ('ra', 'rb'), 'py'

    def __init__(self):
        self.d = tempfile.mkdtemp(prefix='clan-sync-e2e-')
        self.p, self.seats, self.logs = {}, [], {}
        self.names = list(self.RUST) + [self.PY]
        self.peers = os.path.join(self.d, 'peers')
        self.pyhook = os.path.join(self.d, 'pyhook')
        os.makedirs(self.pyhook)
        with open(os.path.join(self.pyhook, 'sitecustomize.py'), 'w') as f:
            f.write('try:\n    import iroh\n    iroh.EndpointBuilder.apply_n0 = iroh.EndpointBuilder.apply_minimal\nexcept Exception:\n    pass\n')
        self.port = {n: free_port() for n in self.RUST}
        self.remote = os.path.join(self.d, 'remote.git')
        sh(self.d, 'git', 'init', '-q', '--bare', '-b', 'main', 'remote.git')
        # keys: Python gets the highest, so it never dials
        seeds = sorted((secrets.token_bytes(32) for _ in self.names), key=public_key)
        self.key = {}
        for n, seed in zip(self.names, seeds):
            sh(self.d, 'git', 'clone', '-q', 'remote.git', n)
            sh(self.dir(n), 'git', 'config', 'user.name', n)
            sh(self.dir(n), 'git', 'config', 'user.email', n + '@example.invalid')
            home = os.path.join(self.dir(n), '.git', 'clan-sync')
            os.makedirs(home, mode=0o700)
            with open(os.path.join(home, 'key.json'), 'w') as f:
                json.dump({'secret': seed.hex()}, f)
            self.key[n] = public_key(seed)
        assert self.key[self.PY] == max(self.key.values())
        self.write_peers()
        n = self.names[0]
        sh(self.dir(n), 'git', 'checkout', '-q', '-B', 'main')
        self.write(n, 'app.txt', ''.join(f'line {i}\n' for i in range(60)))
        sh(self.dir(n), CLAN, 'git-setup')                     # .clan files merge with this clan's merge3
        sh(self.dir(n), 'git', 'add', '-A')
        sh(self.dir(n), 'git', 'commit', '-qm', 'start')
        sh(self.dir(n), 'git', 'push', '-q', 'origin', 'main')
        for m in self.names[1:]:
            sh(self.dir(m), 'git', 'pull', '-q', 'origin', 'main')
            sh(self.dir(m), 'git', 'checkout', '-q', 'main')
        for m in self.names[1:]:
            sh(self.dir(m), CLAN, 'git-setup')

    def write_peers(self, extra=()):
        with open(self.peers + '.tmp', 'w') as f:
            for n in self.RUST:
                f.write(f'{self.key[n]} 127.0.0.1:{self.port[n]}\n')
            for line in extra:
                f.write(line + '\n')
        os.replace(self.peers + '.tmp', self.peers)

    def dir(self, n):
        """'ra' is ra's clone; 'ra/w1' is its seat w1, in the default place next to it."""
        m, _, seat = n.partition('/')
        return os.path.join(self.d, m + '.seats', seat) if seat else os.path.join(self.d, n)

    def env(self, n, daemon=False):
        e = dict(BASE_ENV)
        if n.split('/')[0] in self.RUST:
            e.update(CLANSYNC_LOCAL='1', CLANSYNC_PEERS_FILE=self.peers, CLANSYNC_RELAY_URL=f'http://127.0.0.1:{DEAD}',
                     CLANSYNC_BIND=f'127.0.0.1:{self.port[n] if daemon else 0}')
        else:
            e.update(CLANSYNC_RELAY_URL=f'http://127.0.0.1:{DEAD}')
            if os.environ.get('E2E_PY_N0') != '1':
                e['PYTHONPATH'] = self.pyhook
        return e

    def runner(self, n, what=''):
        if n.split('/')[0] in self.RUST:
            cmd = [CLAN, 'sync']
        else:
            cmd = ['uv', 'run', '-q', '--script', PYTOOL]
        if STRACE:
            cmd = ['strace', '-f', '-qq', '-e', 'trace=connect,sendto,sendmsg,sendmmsg', '-o',
                   os.path.join(self.d, f"{n.replace('/', '_')}-{what or 'cli'}-{time.time_ns()}.strace")] + cmd
        return cmd

    def cli(self, n, *a, check=True):
        return sh(self.dir(n), *self.runner(n), *a, check=check, env=self.env(n))

    def write(self, n, f, text):
        with open(os.path.join(self.dir(n), f), 'w') as h:
            h.write(text)

    def read(self, n, f):
        try:
            return open(os.path.join(self.dir(n), f)).read()
        except FileNotFoundError:
            return ''

    def main(self, f='app.txt'):
        return sh(self.remote, 'git', 'show', 'main:' + f, check=False)

    def log(self, n):
        try:
            return open(os.path.join(self.d, n + '.log')).read()
        except FileNotFoundError:
            return ''

    def wait(self, what, fn, s=60):
        t = time.time()
        while time.time() - t < s:
            if fn():
                return round(time.time() - t, 1)
            time.sleep(.2)
        raise AssertionError(f'timed out after {s} s: {what}\n' + '\n'.join(f'--- {n}\n' + self.log(n)[-2500:] for n in self.names))

    def join(self, host, n):
        inv = subprocess.Popen([*self.runner(host, 'invite'), 'invite', '--yes'], cwd=self.dir(host), env=self.env(host),
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        out = ''
        while 'Waiting' not in out:
            line = inv.stdout.readline()
            assert line, out
            out += line
        ticket = max(out.split(), key=len)
        got = self.cli(n, 'join', ticket, '--name', n)
        out += inv.communicate(timeout=60)[0]
        a, b = re.search(r'must be:\s+(\d{6})', out), re.search(r'invited you:\s+(\d{6})', got)
        assert a and b and a[1] == b[1], (out, got)
        return f'{host} ({impl(host)}) let {n} ({impl(n)}) in, code {a[1]}'

    def start(self, n, *a):
        f = open(os.path.join(self.d, n + '.log'), 'a')
        self.p[n] = subprocess.Popen([*self.runner(n, 'run'), 'run', *a], cwd=self.dir(n), env=self.env(n, daemon=True),
                                     stdout=f, stderr=subprocess.STDOUT)

    def stop(self, n, sig=signal.SIGTERM):
        p = self.p.pop(n)
        for q in (self.tree(p.pid)[1:] if STRACE else [p.pid]):   # under strace, signal the traced processes
            try:
                os.kill(q, sig)
            except ProcessLookupError:
                pass
        p.wait(60)

    def tree(self, pid):
        """pid and all its descendants."""
        kids = {}
        for e in os.listdir('/proc'):
            if e.isdigit():
                try:
                    ppid = int(open(f'/proc/{e}/stat').read().rsplit(')', 1)[1].split()[1])
                    kids.setdefault(ppid, []).append(int(e))
                except (OSError, IndexError, ValueError):
                    pass
        out, todo = [], [pid]
        while todo:
            x = todo.pop()
            out.append(x)
            todo += kids.get(x, [])
        return out

    def udp_ports(self, pid):
        inodes = set()
        for q in self.tree(pid):
            try:
                for fd in os.listdir(f'/proc/{q}/fd'):
                    m = re.match(r'socket:\[(\d+)\]', os.readlink(f'/proc/{q}/fd/{fd}'))
                    if m:
                        inodes.add(m[1])
            except OSError:
                pass
        ports = set()
        for t in ('udp', 'udp6'):
            for line in open(f'/proc/net/{t}').read().splitlines()[1:]:
                f = line.split()
                if f[9] in inodes:
                    ports.add(int(f[1].rsplit(':', 1)[1], 16))
        return sorted(ports)

    def start_python(self):
        """Start py's daemon, find its UDP ports and tell the Rust daemons where it is."""
        self.start(self.PY)
        self.wait("py's endpoint is bound", lambda: 'session of' in self.log(self.PY) and self.udp_ports(self.p[self.PY].pid), 60)
        time.sleep(1)
        ports = self.udp_ports(self.p[self.PY].pid)
        self.write_peers([f'{self.key[self.PY]} 127.0.0.1:{p}' for p in ports])
        return ports

    def status(self, n):
        return self.cli(n, 'status', check=False)

    def settled(self, s=90):
        """Every folder equals main, nothing open, and main is linear."""
        def ok():
            for n in self.names + self.seats:
                if n.split('/')[0] not in self.p:
                    continue
                if (sh(self.dir(n), 'git', 'status', '--porcelain') or 'open:' in self.status(n)
                        or sh(self.dir(n), 'git', 'rev-parse', 'HEAD') != sh(self.remote, 'git', 'rev-parse', 'main')):
                    return False
            return True
        t = self.wait('every folder equal to main, nothing open', ok, s)
        assert not sh(self.remote, 'git', 'rev-list', '--merges', 'main'), 'main must stay linear'
        return t

    def clean_logs(self):
        bad = [n for n in self.names if re.search(r'ALARM|Traceback|panicked|RUST_BACKTRACE', self.log(n))]
        assert not bad, 'alarm or crash in a log\n' + '\n'.join(f'--- {n}\n' + self.log(n)[-3000:] for n in bad)

    def one_leader_per_term(self):
        seen = [m for n in self.names for m in set(re.findall(r'landing changes now \(term (\d+)\)', self.log(n)))]
        assert len(seen) == len(set(seen)), f'two leaders in one term: {seen}'

    def close(self):
        for p in self.p.values():
            p.kill()
        if not KEEP:
            shutil.rmtree(self.d, ignore_errors=True)


def impl(n):
    return 'clan sync' if n.split('/')[0] in ('ra', 'rb', 'rc') else 'Python clansync'


def edit(t, n, line, text, f='app.txt'):
    L = t.read(n, f).splitlines(True)
    L[line] = text + '\n'
    t.write(n, f, ''.join(L))


def submit_all(t, folders, msg):
    """Submit from several folders at the same moment."""
    ps = [subprocess.Popen([*t.runner(n), 'submit', '-m', msg, '--agent', 'claude-' + n.replace('/', '-')], cwd=t.dir(n),
                           env=t.env(n), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) for n in folders]
    outs = [p.communicate()[0] for p in ps]
    return dict(zip(folders, outs))


def clan(t, n, *a, check=True):
    return sh(t.dir(n), CLAN, *a, check=check)


def on_main_clan(t, f='T01.clan'):
    raw = subprocess.run(['git', 'show', 'main:' + f], cwd=t.remote, capture_output=True).stdout
    path = os.path.join(t.d, 'main.clan')
    with open(path, 'wb') as h:
        h.write(raw)
    return sh(t.d, CLAN, 'read', 'data', path, check=False)


def destinations(d):
    """From the strace logs: {process kind: set of (kind, destination)} for packets leaving this machine.

    A UDP connect() to port 1 is a route lookup (which interface reaches the internet); it sends nothing.
    """
    local_ips = {'127.0.0.1', '0.0.0.0', '::1', '::'} | set(sh(d, 'hostname', '-I', check=False).split())
    lan = re.compile(r'^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|169\.254\.|22[4-9]\.|23\d\.|f[cd]|fe80:|ff)')
    out = {}
    for f in os.listdir(d):
        if not f.endswith('.strace'):
            continue
        who = f.split('-')[0]
        for line in open(os.path.join(d, f), errors='replace'):
            if 'connect(' in line and 'htons(1)' in line:
                continue
            if 'htons(53)' in line:
                out.setdefault(who, set()).add(('dns', re.findall(r'"([\d.]+|[0-9a-f:]+)"', line)[-1:][0] if '"' in line else '?'))
                continue
            for ip in re.findall(r'inet_addr\("([\d.]+)"\)', line) + re.findall(r'inet_pton\(AF_INET6, "([0-9a-f:.]+)"', line):
                if ip in local_ips or ip.startswith('127.') or ip.startswith('::ffff:127.') or ip == '::ffff:0.0.0.0':
                    continue
                out.setdefault(who, set()).add(('lan' if lan.match(ip) else 'internet', ip))
    return out


# ---------------------------------------------------------------- the run
def main():
    if not os.path.exists(CLAN):
        sys.exit(f'build clan first (cargo build -p clan-cli), or set CLAN; not found: {CLAN}')
    t = Team()
    steps = []

    def step(name, fn):
        t0 = time.time()
        out = fn()
        steps.append(name)
        print(f'PASS {name} ({time.time() - t0:.0f} s){": " + out if out else ""}', flush=True)

    try:
        # -- membership: Rust creates, a Rust member joins it, Python joins it, and a Rust clone joins through Python
        step('ra creates the session with clan sync', lambda: t.cli('ra', 'create', '--name', 'ra', '--budget', '0').splitlines()[0])
        step('Rust to Rust join', lambda: t.join('ra', 'rb'))
        step('Python joins a clan sync session', lambda: t.join('ra', 'py'))

        def python_invites_rust():
            # a fourth clone joins through py's invite, then leaves the clone (the member stays listed; it never runs)
            sh(t.d, 'git', 'clone', '-q', 'remote.git', 'rc')
            sh(t.dir('rc'), 'git', 'checkout', '-q', 'main')
            os.makedirs(os.path.join(t.dir('rc'), '.git', 'clan-sync'), mode=0o700)
            seed = secrets.token_bytes(32)
            while public_key(seed) > t.key["py"]:
                seed = secrets.token_bytes(32)
            with open(os.path.join(t.dir('rc'), '.git', 'clan-sync', 'key.json'), 'w') as f:
                json.dump({'secret': seed.hex()}, f)
            out = t.join('py', 'rc')
            sess = json.load(open(os.path.join(t.dir('rc'), '.git', 'clan-sync', 'session.json')))
            assert sess['s']['order'] == ['ra', 'rb', 'py', 'rc'], sess['s']['order']
            assert 'left the session' in sh(t.dir('rc'), CLAN, 'sync', 'leave', env=dict(t.env('ra')))
            return out + '; session.json written by clan sync lists ra, rb, py, rc'
        t.RUST = ('ra', 'rb', 'rc')
        t.port['rc'] = free_port()
        step('clan sync joins through a Python invite', python_invites_rust)
        t.RUST = ('ra', 'rb')

        # -- Phase A: the Python daemon takes the lease and lands everything
        def up_python_first():
            ports = t.start_python()
            t.wait('py takes the lease', lambda: 'landing changes now' in t.log('py'), 90)
            for n in t.RUST:
                t.start(n)
            t.wait('all links up', lambda: all(t.log(n).count('connected to') >= 2 for n in t.names), 120)
            t.wait('routes reported', lambda: all(re.search(r'\b(py|ra|rb): (direct|relayed)', t.log(n)) for n in t.names), 30)
            routes = sorted(set(f'{n}->{m}: {how}' for n in t.names for m, how in re.findall(r'\b(py|ra|rb): ((?:direct|relayed)[^\n]*)', t.log(n))))
            return f'py at UDP {ports}; ' + '; '.join(routes)
        step('three daemons (2 Rust, 1 Python) connect over iroh', up_python_first)

        def concurrent_different_lines():
            edit(t, 'ra', 10, 'ra: function one')
            edit(t, 'rb', 30, 'rb: function two')
            edit(t, 'py', 50, 'py: function three')
            outs = submit_all(t, ['ra', 'rb', 'py'], 'parallel work')
            assert all(re.search(r'submitted \w+:[0-9a-f]+ \(app.txt\)', o) for o in outs.values()), outs
            t.wait('all three land', lambda: all(x in t.main() for x in ('ra: function one', 'rb: function two', 'py: function three')))
            took = t.settled()
            log = sh(t.remote, 'git', 'log', '--format=%B', 'main')
            assert '"seq": "py"' in log, 'py should have landed them'
            return f'landed by the Python sequencer; every folder equal to main {took} s later'
        step('concurrent submits to different lines (Python lands)', concurrent_different_lines)

        def same_line_clash():
            edit(t, 'ra', 5, 'ra version')
            edit(t, 'py', 5, 'py version')
            submit_all(t, ['ra', 'py'], 'same line')
            t.wait('one of them lands', lambda: 'ra version' in t.main() or 'py version' in t.main())
            winner = 'ra' if 'ra version' in t.main() else 'py'
            loser = 'py' if winner == 'ra' else 'ra'
            t.wait('the loser is paused', lambda: 'PAUSED' in t.status(loser))
            taken = 'TAKEN BACK' in t.log(loser)                # or paused before its own submit went out
            assert f'{loser} version' in t.read(loser, 'app.txt') and '<<<<' not in t.read(loser, 'app.txt'), 'loser files must be untouched'
            assert 'resolve' in t.cli(loser, 'submit', '-m', 'x', check=False)
            t.cli(loser, 'resolve')
            x = t.read(loser, 'app.txt')
            assert '<<<<<<<' in x and 'ra version' in x and 'py version' in x, x
            t.write(loser, 'app.txt', re.sub(r'<{7}.*?>{7}[^\n]*\n', 'both versions\n', x, flags=re.S))
            t.cli(loser, 'submit', '-m', 'merged by hand')
            t.wait('the fix lands', lambda: 'both versions' in t.main())
            t.settled()
            return f'{winner} ({impl(winner)}) landed; {loser} ({impl(loser)}) was {"TAKEN BACK and " if taken else ""}PAUSED, resolved, landed'
        step('same-line clash between clan sync and Python', same_line_clash)

        # -- Phase B: Python hands over; a Rust daemon lands from now on, with Python as a peer
        def handover():
            t.stop('py')
            t.wait('a Rust daemon takes the lease', lambda: any('landing changes now' in t.log(n) for n in t.RUST), 120)
            boss = next(n for n in t.RUST if 'landing changes now' in t.log(n))
            t.start_python()
            t.wait('py is back', lambda: t.log('py').count('connected to') >= 4, 120)
            edit(t, 'py', 20, 'py while rust lands')
            t.cli('py', 'submit', '-m', 'after the handover')
            t.wait('lands', lambda: 'py while rust lands' in t.main())
            t.settled()
            assert f'"seq": "{boss}"' in sh(t.remote, 'git', 'log', '-1', '--format=%B', 'main')
            return f'{boss} took the lease when py stopped, and landed py\'s change'
        step('Python hands the lease to clan sync', handover)

        def clan_keys():
            clan(t, 'ra', 'create', '--title', 'T01', '--brief', 'a task', '--output', 'T01.clan')
            t.cli('ra', 'submit', '-m', 'task')
            t.wait('the task reaches everyone', lambda: all(os.path.exists(os.path.join(t.dir(n), 'T01.clan')) for n in t.names))
            t.settled()
            paused_before = {n: t.log(n).count('PAUSED') for n in t.names}
            for n in t.names:
                clan(t, n, 'patch-data', 'T01.clan', '--set', f'note_{n}=hi', '--agent', n, '--action', 'note')
            submit_all(t, t.names, 'notes')
            t.wait('all notes on main and everywhere', lambda: all(f'note_{n}' in on_main_clan(t) for n in t.names)
                   and all(all(f'note_{m}' in clan(t, n, 'read', 'data', 'T01.clan') for m in t.names) for n in t.names))
            assert {n: t.log(n).count('PAUSED') for n in t.names} == paused_before, 'different keys must not pause'
            t.settled()
            return 'three members set different keys of one .clan at once; merge3 merged them, nobody paused'
        step('concurrent .clan key edits merge', clan_keys)

        def clan_claim():
            for n in ('rb', 'py'):
                clan(t, n, 'patch-data', 'T01.clan', '--set', f'owner={n}', '--agent', n, '--action', 'claim')
            submit_all(t, ['rb', 'py'], 'claim')
            t.wait('one claim lands', lambda: 'owner:' in on_main_clan(t))
            winner = 'rb' if 'owner: rb' in on_main_clan(t) else 'py'
            loser = 'py' if winner == 'rb' else 'rb'
            t.wait('the loser is paused', lambda: 'PAUSED' in t.status(loser))
            out = t.cli(loser, 'resolve')
            assert f'owner: {winner}' in clan(t, loser, 'read', 'data', 'T01.clan'), 'after resolve the landed claim must win'
            assert loser in clan(t, loser, 'read', 'report', 'T01.clan'), "the loser's claim must be recorded"
            t.cli(loser, 'submit', '-m', 'after resolve')
            t.wait('it lands', lambda: 'open:' not in t.status(loser))
            assert f'owner: {winner}' in on_main_clan(t), 'the landed claim was overwritten'
            t.settled()
            return f'{winner} won the claim; {loser} ({impl(loser)}) paused, resolve kept the landed value: {out.splitlines()[0][:70]}'
        step('same-key .clan clash pauses one and resolves', clan_claim)

        def clan_claim_rust():
            for n in ('ra', 'rb'):
                clan(t, n, 'patch-data', 'T01.clan', '--set', f'reviewer={n}', '--agent', n, '--action', 'claim review')
            submit_all(t, ['ra', 'rb'], 'claim review')
            t.wait('one claim lands', lambda: 'reviewer:' in on_main_clan(t))
            winner = 'ra' if 'reviewer: ra' in on_main_clan(t) else 'rb'
            loser = 'rb' if winner == 'ra' else 'ra'
            t.wait('the loser is paused', lambda: 'PAUSED' in t.status(loser))
            out = t.cli(loser, 'resolve')
            assert 'kept what your teammates already landed' in out, out
            assert f'reviewer: {winner}' in clan(t, loser, 'read', 'data', 'T01.clan')
            assert loser in clan(t, loser, 'read', 'report', 'T01.clan')
            t.cli(loser, 'submit', '-m', 'after resolve')
            t.wait('it lands', lambda: 'open:' not in t.status(loser))
            t.settled()
            assert f'reviewer: {winner}' in on_main_clan(t) and 'owner:' in on_main_clan(t)
            return f'{winner} won; {loser} resolved with the built-in merge3 (no subprocess)'
        step('same-key .clan clash between two clan sync members', clan_claim_rust)

        def seats():
            out = t.cli('ra', 'seat', 'add', 'w1')
            assert 'is ready' in out and os.path.isdir(t.dir('ra/w1')), out
            t.seats.append('ra/w1')
            assert 'w1' in t.cli('ra', 'seat', 'list')
            assert 'main clone' in t.cli('ra/w1', 'run', check=False), 'run must refuse inside a seat'
            edit(t, 'ra/w1', 40, 'w1: seat work')
            edit(t, 'py', 45, 'py: alongside the seat')
            edit(t, 'rb', 55, 'rb: alongside the seat')
            outs = submit_all(t, ['ra/w1', 'py', 'rb'], 'seat round')
            assert all('submitted' in o for o in outs.values()), outs
            t.wait('all land', lambda: all(x in t.main() for x in ('w1: seat work', 'py: alongside the seat', 'rb: alongside the seat')))
            t.settled()
            assert '"agent": "claude-ra-w1"' in sh(t.remote, 'git', 'log', '--format=%B', 'main'), "the seat's agent must be recorded"
            assert 'w1: seat work' in t.read('py', 'app.txt')
            assert 'seat ra/w1' not in t.status('ra') and '(in seat w1)' in t.status('ra/w1')
            # two seats-worth of clash: the seat and its own main folder change one line; only one is paused
            edit(t, 'ra/w1', 3, 'w1 same line')
            edit(t, 'ra', 3, 'ra main same line')
            submit_all(t, ['ra/w1', 'ra'], 'race in one member')
            t.wait('one folder of ra is paused', lambda: 'PAUSED' in t.status('ra'))
            st = t.status('ra')
            loser = 'ra/w1' if '[w1] PAUSED' in st else 'ra'
            t.cli(loser, 'resolve')
            x = t.read(loser, 'app.txt')
            t.write(loser, 'app.txt', re.sub(r'<{7}.*?>{7}[^\n]*\n', 'both folders\n', x, flags=re.S))
            t.cli(loser, 'submit', '-m', 'merged by hand')
            t.wait('lands', lambda: 'both folders' in t.main())
            t.settled()
            if loser == 'ra/w1':                               # no --agent: a seat submits as itself
                assert '"agent": "w1"' in sh(t.remote, 'git', 'log', '-1', '--format=%B', 'main')
            out = t.cli('ra', 'seat', 'remove', 'w1')
            t.seats.remove('ra/w1')
            assert not os.path.exists(t.dir('ra/w1')), out
            return f'a seat of ra submitted alongside rb and py; a clash inside ra paused only {loser}'
        step('seats', seats)

        def leftovers():
            t.clean_logs()
            t.one_leader_per_term()
            n = sh(t.remote, 'git', 'rev-list', '--count', 'main')
            for x in list(t.p):
                t.stop(x)
            for x in t.names:
                assert 'stopped.' in t.log(x).splitlines()[-1], f'{x} did not stop cleanly: ' + t.log(x)[-500:]
            return f'{n} commits on main, linear, no alarms or crashes; every daemon stopped cleanly'
        step('clean shutdown and logs', leftovers)

        if STRACE:
            def network():
                seen = destinations(t.d)
                rust = {k: v for k, v in seen.items() if k in ('ra', 'rb', 'rc')}
                assert not rust, f'clan sync sent packets beyond this machine: {rust}'
                py = seen.get('py', set())
                bad = sorted(x for x in py if x[0] != 'lan')
                assert not bad, f'the Python peer reached beyond the LAN: {bad}'
                lan = sorted(ip for _, ip in py)
                return ('clan sync: nothing beyond this machine; Python clansync: '
                        + (f'only LAN port-mapping probes (UPnP/NAT-PMP, cannot be turned off from outside clansync.py) to {lan}' if lan else 'nothing either'))
            step('localhost only', network)
        print(f'ALL PASSED ({len(steps)} steps); logs in {t.d}' if KEEP else f'ALL PASSED ({len(steps)} steps)')
    except BaseException:
        import traceback
        traceback.print_exc()
        print('FAILED; logs in ' + t.d, flush=True)
        globals()['KEEP'] = True
        t.close()
        sys.exit(1)
    t.close()


if __name__ == '__main__':
    main()
