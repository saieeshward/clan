#!/usr/bin/env python3
"""End-to-end test of `clan sync` protocol v0.5, several laptops on one machine.

Three `clan sync run` daemons (members a, b, c), each in its own clone, with a
local bare repository standing in for GitHub, real processes, real git and real
iroh (QUIC) links over 127.0.0.1. Faults are injected for real: kill -9, a
pre-receive hook on the bare repo, forged refs, a copied clone, foreign pushes.

    cargo build -p clan-cli
    python3 crates/clan-cli/tests/sync_e2e.py [--keep] [only-these-steps ...]

Environment:
    CLAN       the clan binary to test (default: target/debug/clan of this repo)
    CLANSYNC_PY  Python clansync, for the v0.3 refusal checks (skipped if absent;
               run with `uv run --script`, UV_OFFLINE=1)

Nothing here needs the internet: the daemons run with CLANSYNC_LOCAL=1 (no
relays, no address lookup, no port mapping) and find each other through a peers
file. Protocol timing is shortened through CLANSYNC_LEASE and friends.
"""
import json, os, re, secrets, shutil, signal, socket, statistics, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, '..', '..', '..'))
CLAN = os.path.abspath(os.environ.get('CLAN', os.path.join(REPO, 'target', 'debug', 'clan')))
PYTOOL = os.environ.get('CLANSYNC_PY', '/home/shrey/clan-sync/tool/clansync.py')
KEEP = '--keep' in sys.argv
ONLY = [a for a in sys.argv[1:] if not a.startswith('--')]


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
                NO_PROXY='127.0.0.1,localhost,::1', no_proxy='127.0.0.1,localhost,::1',
                # protocol timing, shortened (seconds)
                CLANSYNC_LEASE='8', CLANSYNC_RENEW='2', CLANSYNC_MARGIN='2', CLANSYNC_HB='0.5',
                CLANSYNC_FAST_WAIT='1', CLANSYNC_PUSH_EVERY='5')
for k in ('http_proxy', 'https_proxy', 'all_proxy', 'CLANSYNC_RELAY_URL'):
    BASE_ENV.pop(k, None)
BASE_ENV['XDG_CONFIG_HOME'] = tempfile.mkdtemp(prefix='clan-sync-e2e-cfg-')
os.makedirs(os.path.join(BASE_ENV['XDG_CONFIG_HOME'], 'clan'), exist_ok=True)
open(os.path.join(BASE_ENV['XDG_CONFIG_HOME'], 'clan', 'welcomed'), 'w').write('x')


def sh(cwd, *a, check=True, env=None, timeout=300):
    r = subprocess.run(a, cwd=cwd, env=env or BASE_ENV, capture_output=True, text=True, timeout=timeout)
    if check and r.returncode:
        raise AssertionError(f'{a} in {cwd}: {r.stdout}{r.stderr}')
    return (r.stdout + r.stderr).strip()


class Team:
    def __init__(self, names=('a', 'b', 'c')):
        self.d = tempfile.mkdtemp(prefix='clan-sync-e2e-')
        self.names = list(names)
        self.p, self.port, self.key = {}, {}, {}
        self.peers = os.path.join(self.d, 'peers')
        self.remote = os.path.join(self.d, 'remote.git')
        sh(self.d, 'git', 'init', '-q', '--bare', '-b', 'main', 'remote.git')
        for n in self.names:
            self.clone(n)
        n = self.names[0]
        self.write(n, 'app.txt', ''.join(f'line {i}\n' for i in range(60)))
        sh(self.dir(n), 'git', 'add', '-A')
        sh(self.dir(n), 'git', 'commit', '-qm', 'start')
        sh(self.dir(n), 'git', 'push', '-q', 'origin', 'main')
        for m in self.names[1:]:
            sh(self.dir(m), 'git', 'pull', '-q', 'origin', 'main')
        self.write_peers()

    def clone(self, n, port=None):
        sh(self.d, 'git', 'clone', '-q', 'remote.git', n)
        sh(self.dir(n), 'git', 'checkout', '-q', '-B', 'main')
        sh(self.dir(n), 'git', 'config', 'user.name', n)
        sh(self.dir(n), 'git', 'config', 'user.email', n + '@example.invalid')
        home = os.path.join(self.dir(n), '.git', 'clan-sync')
        os.makedirs(home, mode=0o700, exist_ok=True)
        seed = secrets.token_bytes(32)
        with open(os.path.join(home, 'key.json'), 'w') as f:
            json.dump({'secret': seed.hex()}, f)
        self.port[n] = port or free_port()

    def write_peers(self):
        """Peers file: <endpoint id> <ip:port>; ids are read from the clones' keys via the daemons' status."""
        lines = []
        for n in self.port:
            k = self.pubkey(n)
            if k:
                lines.append(f'{k} 127.0.0.1:{self.port[n]}')
        with open(self.peers + '.tmp', 'w') as f:
            f.write('\n'.join(lines) + '\n')
        os.replace(self.peers + '.tmp', self.peers)

    def pubkey(self, n):
        """The member's public key, from the clan state on the remote (once it is a member)."""
        st = self.g_state()
        for name, k in (st or {}).get('members', []):
            if name == n:
                return k
        return self.key.get(n)

    def dir(self, n):
        return os.path.join(self.d, n)

    def env(self, n, daemon=False, port=None):
        e = dict(BASE_ENV)
        e.update(CLANSYNC_LOCAL='1', CLANSYNC_PEERS_FILE=self.peers, CLANSYNC_RELAY_URL=f'http://127.0.0.1:{DEAD}',
                 CLANSYNC_BIND=f'127.0.0.1:{(port or self.port[n]) if daemon else 0}')
        return e

    def cli(self, n, *a, check=True, timeout=300):
        return sh(self.dir(n), CLAN, 'sync', *a, check=check, env=self.env(n), timeout=timeout)

    def write(self, n, f, text):
        with open(os.path.join(self.dir(n), f), 'w') as h:
            h.write(text)

    def read(self, n, f):
        try:
            return open(os.path.join(self.dir(n), f)).read()
        except FileNotFoundError:
            return ''

    def log(self, n):
        try:
            return open(os.path.join(self.d, n + '.log')).read()
        except FileNotFoundError:
            return ''

    def wait(self, what, fn, s=60):
        t = time.time()
        while time.time() - t < s:
            r = fn()
            if r:
                return r
            time.sleep(.1)
        raise AssertionError(f'timed out after {s} s: {what}\n' + '\n'.join(f'--- {n}\n' + self.log(n)[-3000:] for n in self.p))

    def start(self, n, port=None):
        f = open(os.path.join(self.d, n + '.log'), 'a')
        f.write(f'==== start {time.strftime("%H:%M:%S")}\n')
        f.flush()
        self.p[n] = subprocess.Popen([CLAN, 'sync', 'run'], cwd=self.dir(n), env=self.env(n, daemon=True, port=port),
                                     stdout=f, stderr=subprocess.STDOUT)

    def stop(self, n, sig=signal.SIGTERM):
        p = self.p.pop(n)
        try:
            p.send_signal(sig)
        except ProcessLookupError:
            pass
        p.wait(60)

    def alive(self, n):
        return n in self.p and self.p[n].poll() is None

    def status(self, n):
        try:
            return json.load(open(os.path.join(self.dir(n), '.git', 'clan-sync', 'status.json')))
        except (OSError, ValueError):
            return None

    def leader(self):
        """The leader, as the running daemons see it, once they agree."""
        seen = {(self.status(n) or {}).get('leader') for n in self.p if self.alive(n)}
        return seen.pop() if len(seen) == 1 and None not in seen else None

    def g_state(self):
        r = subprocess.run(['git', 'log', '-1', '--format=%B', 'refs/clan/state'], cwd=self.remote,
                           capture_output=True, text=True)
        try:
            return json.loads(r.stdout)
        except ValueError:
            return None

    def g_rev(self, ref='refs/clan/state'):
        return sh(self.remote, 'git', 'rev-parse', '-q', '--verify', ref, check=False)

    def main(self, f):
        return sh(self.remote, 'git', 'show', 'main:' + f, check=False)

    def entries(self, n):
        """The rids of the entries of n's durable log."""
        out = sh(self.dir(n), 'git', 'log', '--first-parent', '--format=%B%x01', 'refs/clan-sync/log', check=False)
        rids = []
        for m in out.split('\x01'):
            for line in m.splitlines():
                if line.startswith('Clan-Sync-Entry: '):
                    rids.append(json.loads(line[len('Clan-Sync-Entry: '):])['rid'])
        return rids[::-1]

    def join(self, host, n):
        inv = subprocess.Popen([CLAN, 'sync', 'invite', '--yes'], cwd=self.dir(host), env=self.env(host),
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        out = ''
        while 'Waiting' not in out:
            line = inv.stdout.readline()
            assert line, out
            out += line
        ticket = max(out.split(), key=len)
        got = self.cli(n, 'join', ticket, '--name', n)
        out += inv.communicate(timeout=200)[0]
        a, b = re.search(r'must be:\s+(\d{6})', out), re.search(r'invited you:\s+(\d{6})', got)
        assert a and b and a[1] == b[1], (out, got)
        assert inv.returncode == 0, out
        self.write_peers()
        return f'{host} let {n} in, code {a[1]}'

    def submit(self, n, f, text, msg, wait=True):
        self.write(n, f, text)
        t0 = time.time()
        out = self.cli(n, 'submit', '-m', msg, *(['--wait'] if wait else []))
        ms = (time.time() - t0) * 1000
        m = re.search(r'committed [0-9a-f]+ \((\d+) ms\)', out)
        if wait:
            assert m, out
        return out, (int(m[1]) if m else None), ms

    def in_sync(self, names=None):
        """Every running daemon has committed the same log and its folder shows it."""
        names = [n for n in (names or self.p) if self.alive(n)]
        sts = [self.status(n) or {} for n in names]
        mains = {s.get('main') for s in sts}
        return len(mains) == 1 and None not in mains and all(s.get('log') == s.get('commit') for s in sts)

    def close(self):
        for p in self.p.values():
            if p.poll() is None:
                p.kill()
        if not KEEP:
            shutil.rmtree(self.d, ignore_errors=True)
            shutil.rmtree(BASE_ENV['XDG_CONFIG_HOME'], ignore_errors=True)
        else:
            print('kept', self.d)


def pct(xs, q):
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(round(q * (len(xs) - 1))))]


def lat_line(name, xs):
    return f'{name}: n={len(xs)} median {statistics.median(xs):.0f} ms, p90 {pct(xs, .9):.0f} ms, min {min(xs):.0f}, max {max(xs):.0f}'


# ---------------------------------------------------------------- the run
def main():
    if not os.path.exists(CLAN):
        sys.exit(f'build clan first (cargo build -p clan-cli), or set CLAN; not found: {CLAN}')
    t = Team()
    results, lat = [], {}

    def step(name, fn):
        if ONLY and not any(o in name for o in ONLY) and not name.startswith('setup'):
            return
        t0 = time.time()
        out = fn()
        results.append(name)
        print(f'PASS {name} ({time.time() - t0:.0f} s){": " + out if out else ""}', flush=True)

    try:
        def setup():
            out = t.cli('a', 'create', '--name', 'a', '--budget', '0')
            assert 'v0.5' in out, out
            t.write_peers()
            t.start('a')
            t.wait('a leads', lambda: (t.status('a') or {}).get('role') == 'L', 60)
            r = [t.join('a', 'b')]
            t.start('b')
            r.append(t.join('a', 'c'))
            t.start('c')
            t.write_peers()
            t.wait('all linked', lambda: all(t.log(n).count('connected to') >= 2 for n in 'abc'), 60)
            t.wait('one leader, all in sync', lambda: t.leader() and t.in_sync(), 60)
            return '; '.join(r) + f'; leader {t.leader()}'
        step('setup: create, invite b and c, three daemons linked', setup)

        def fast_path():
            ms, wall = [], []
            for i in range(12):
                n = 'bc'[i % 2]
                out, m, w = t.submit(n, f'fast-{i}.txt', f'fast {i}\n', f'fast {i}')
                ms.append(m)
                wall.append(w)
            t.wait('mirrored to main', lambda: t.main('fast-11.txt') == 'fast 11', 30)
            lead_fast = [x['ms'] for n in t.p for x in (t.status(n) or {}).get('lat', []) if x.get('at') == 'leader' and x.get('how') == 'fast']
            lat['fast submit (daemon: request to committed answer)'] = ms
            lat['fast submit (CLI wall clock, incl. process start)'] = wall
            assert statistics.median(ms) < 600, ms
            return lat_line('daemon', ms) + '; ' + lat_line('CLI', wall) + f'; leader saw {len(lead_fast)} fast commits'
        step('fast path: all members up, submit --wait', fast_path)

        def task_flow():
            out = json.loads(t.cli('b', 'task', 'claim', 'T1', '--agent', 'b-agent', '--json'))
            assert out['yes'] and out['epoch'] == 1, out
            r = subprocess.run([CLAN, 'sync', 'task', 'claim', 'T1', '--agent', 'c-agent', '--json'], cwd=t.dir('c'),
                               env=t.env('c'), capture_output=True, text=True)
            assert r.returncode == 1 and 'taken by b-agent' in r.stdout, (r.returncode, r.stdout, r.stderr)
            took = subprocess.run([CLAN, 'sync', 'task', 'takeover', 'T1', '--epoch', '1', '--agent', 'c-agent'],
                                  cwd=t.dir('c'), env=t.env('c'), capture_output=True, text=True)
            assert took.returncode == 1, took.stdout + took.stderr       # b-agent is not quiet for 600 s
            t.write('b', 'task1.txt', 'T1 work\n')
            out = t.cli('b', 'submit', '-m', 'T1 patch', '--agent', 'b-agent', '--task', 'T1', '--epoch', '1', '--done', '--wait')
            assert 'committed' in out, out
            st = t.cli('a', 'task', 'status', 'T1')
            assert 'done by b-agent' in st, st
            # a zombie's stale patch is refused, its edits do not land
            t.write('c', 'zombie.txt', 'stale\n')
            out = t.cli('c', 'submit', '-m', 'zombie', '--agent', 'b-agent', '--task', 'T1', '--epoch', '1', '--wait', check=False)
            assert 'refused' in out, out
            assert t.main('zombie.txt') == '' or 'fatal' in t.main('zombie.txt')
            ms = [json.loads(t.cli('c', 'task', 'claim', f'L{i}', '--json'))['ms'] for i in range(8)]
            lat['task claim (fast)'] = ms
            return 'claim, refused second claim, refused early takeover, done, zombie patch refused; ' + lat_line('claim', ms)
        step('tasks: claim / takeover / patch / done with epochs', task_flow)

        def work_loop():
            """clan task: the whole step per command, across members; says whether it landed."""
            def run(n, *a):
                r = subprocess.run([CLAN, *a], cwd=t.dir(n), env=t.env(n), capture_output=True, text=True, timeout=300)
                return r.returncode, r.stdout + r.stderr
            code, out = run('b', 'task', 'new', 'W1', 'Work one', '--brief', 'do it', '--agent', 'clan-b')
            assert code == 0 and 'landed: committed' in out, out
            t.wait('W1 reaches c', lambda: os.path.exists(os.path.join(t.dir('c'), 'tasks', 'W1.clan')), 30)
            ps = {n: subprocess.Popen([CLAN, 'task', 'claim', 'W1', '--agent', f'clan-{n}-a'], cwd=t.dir(n), env=t.env(n),
                                      stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) for n in 'bc'}
            res = {n: (p.wait(300), p.stdout.read()) for n, p in ps.items()}
            won = [n for n, (c, _) in res.items() if c == 0]
            lost = [n for n, (c, _) in res.items() if c == 1]
            assert len(won) == 1 and len(lost) == 1, res
            w, l = won[0], lost[0]
            assert 'is yours' in res[w][1] and 'landed: committed' in res[w][1], res
            # the loser asks on the task; the winner's beat sends only the task file
            code, out = run(l, 'msg', f'clan-{w}-a', 'need help?', '--task', 'W1', '--agent', f'clan-{l}-a')
            assert code == 0 and 'landed' in out, out
            t.write(w, 'half.txt', 'half done\n')
            code, out = run(w, 'task', 'beat', 'W1', '--note', 'halfway', '--agent', f'clan-{w}-a')
            assert code == 0 and 'landed: committed' in out, out
            t.wait('the beat reaches the other member', lambda: 'halfway' in run(l, 'read', 'data', 'tasks/W1.clan')[1], 30)
            assert t.read(l, 'half.txt') == '', 'beat must not carry the folder\'s other edits'
            code, out = run(l, 'task', 'done', 'W1', '-m', 'not mine', '--agent', f'clan-{l}-a')
            assert code == 1 and 'not yours' in out, out
            code, out = run(w, 'task', 'done', 'W1', '-m', 'built it', '--agent', f'clan-{w}-a')
            assert code == 0 and 'landed: committed' in out, out
            t.wait('the work lands with done', lambda: t.read(l, 'half.txt') == 'half done\n', 30)
            return f'{w} won the claim race, {l} was told to take another; beat sent only the task file; done landed the work'
        step('clan task: one command per step, across members', work_loop)

        def coldstart_trial():
            """The cold-start trial, replayed: two seats on one file, Python bytecode appearing untracked,
            done hitting a conflict, resolve, then a plain submit. Afterwards the log and the task files
            agree, nothing claims done that the log does not, and no generated file is tracked."""
            n = 'b'
            B = t.dir(n)
            env = t.env(n)

            def run(cwd, *a):
                r = subprocess.run([CLAN, *a], cwd=cwd, env=env, capture_output=True, text=True, timeout=300)
                return r.returncode, r.stdout + r.stderr

            def put(d, f, data):
                p = os.path.join(d, f)
                os.makedirs(os.path.dirname(p), exist_ok=True)
                with open(p, 'wb' if isinstance(data, bytes) else 'w') as h:
                    h.write(data)

            def get(d, f, mode='r'):
                try:
                    return open(os.path.join(d, f), mode).read()
                except FileNotFoundError:
                    return None

            def on_main(f):
                """f as committed by the log (b's main branch follows it at once; GitHub's a little later)."""
                r = subprocess.run(['git', 'show', 'main:' + f], cwd=B, capture_output=True)
                return r.stdout if r.returncode == 0 else None

            def main_fields(task):
                """status and owner of tasks/<task>.clan on main (GitHub's copy)."""
                p = os.path.join(t.d, f'{task}.main.clan')
                with open(p, 'wb') as h:
                    h.write(on_main(f'tasks/{task}.clan'))
                code, out = run(t.d, 'read', 'data', p)
                f = dict(re.findall(r'^(status|owner): (\S+)', out, re.M))
                return f.get('status'), f.get('owner')

            def log_of(task):
                return json.loads(t.cli(n, 'task', 'status', task, '--json'))[task]

            def agree(task):
                """The committed task file mirrors the log: never more, never less."""
                seen = []

                def ok():
                    lg, got = log_of(task), main_fields(task)
                    want = ('done' if lg['done'] else 'claimed' if lg['owner'] else 'open', lg['owner'] or 'none')
                    seen.append((got, want))
                    return got == want
                try:
                    t.wait(f'{task}: file and log agree', ok, 10)
                except AssertionError:
                    raise AssertionError(f'{task}: committed file says {seen[-1][0]}, log says {seen[-1][1]}')

            doc = '"""Text helpers."""\n\n\ndef slugify(text):\n    return text\n'
            put(B, 'textkit/__init__.py', doc)
            put(B, 'assets/logo.bin', b'\x00logo v0\n')
            code, out = run(B, 'sync', 'submit', '--only', 'textkit/__init__.py', 'assets/logo.bin', '-m', 'textkit', '--wait')
            assert code == 0 and 'committed' in out, out
            for task, sym in (('X1', 'wrap'), ('X2', 'title_case')):
                code, out = run(B, 'task', 'new', task, sym, '--brief', f'write {sym}', '--files',
                                'textkit/__init__.py,assets/logo.bin', '--symbols', sym, '--agent', f'clan-{n}')
                assert code == 0 and 'landed' in out, out
            seats = {}
            for s in 'xy':
                code, out = run(B, 'sync', 'seat', 'add', f'clan-{n}-{s}')
                assert code == 0, out
                seats[s] = re.search(r'is ready: (\S+)', out)[1]
            X, Y = seats['x'], seats['y']
            t.wait('the seats have the tasks', lambda: all(get(d, 'tasks/X2.clan', 'rb') for d in (X, Y)), 30)
            for d, task in ((X, 'X1'), (Y, 'X2')):
                code, out = run(d, 'task', 'claim', task)
                assert code == 0 and 'is yours' in out, out
            pyc = 'textkit/__pycache__/__init__.cpython-312.pyc'
            # x works first and leaves its edits unsubmitted; running Python made bytecode in both seats
            put(X, 'textkit/__init__.py', '"""Text helpers, wrapped."""\n\n\ndef slugify(text):\n    return text\n\n\ndef wrap(t, w):\n    return [t]\n')
            put(X, 'assets/logo.bin', b'\x00logo by x\n')
            put(X, pyc, b'\x00\x01x bytecode')
            put(Y, 'textkit/__init__.py', '"""Text helpers, titled."""\n\n\ndef slugify(text):\n    return text\n\n\ndef title_case(t):\n    return t.title()\n')
            put(Y, 'assets/logo.bin', b'\x00logo by y\n')
            put(Y, pyc, b'\x00\x01y bytecode')
            put(Y, 'notes.txt', 'scratch\n')
            # y finishes first: done sends only the task's work, never the bytecode
            code, out = run(Y, 'task', 'done', 'X2', '-m', 'title_case')
            assert code == 0 and 'landed: committed' in out, out
            assert pyc in out and 'generated' in out and 'notes.txt' in out and '--only notes.txt' in out, out
            assert on_main(pyc) is None, 'bytecode must never be sent by done'
            assert on_main('notes.txt') is None, 'done sends only the task\'s files'
            agree('X2')
            # x's unsubmitted edits now clash: x's folder pauses
            t.wait('x pauses', lambda: ((t.status(n) or {}).get('seats', {}).get(f'clan-{n}-x') or {}).get('blocked'), 30)
            before = get(X, 'tasks/X1.clan', 'rb')
            code, out = run(X, 'task', 'done', 'X1', '-m', 'wrap')
            assert code == 1, (code, out)
            assert out.startswith('NOT done: not landed') and 'try: clan sync resolve' in out, out
            assert 'is done' not in out, out
            assert get(X, 'tasks/X1.clan', 'rb') == before, 'a done that did not land must leave the task file as it was'
            lg = log_of('X1')
            assert lg['owner'] == f'clan-{n}-x' and not lg['done'], lg
            code, out = run(X, 'task', 'list')
            assert re.search(r'X1\s.*claimed', out) and not re.search(r'X1\s.*done', out), out
            # resolve: markers only where there are markers; the binary file keeps x's version
            code, out = run(X, 'sync', 'resolve')
            assert code == 0, out
            assert re.search(r'markers \(<<<<<<<\) are now in: textkit/__init__\.py\.', out), out
            assert 'assets/logo.bin is binary' in out and '--theirs assets/logo.bin' in out, out
            assert pyc not in out, out
            assert get(X, 'assets/logo.bin', 'rb') == b'\x00logo by x\n'
            # a plain submit with the markers still in is refused
            code, out = run(X, 'sync', 'submit', '-m', 'X1 work', '--agent', f'clan-{n}-x', '--wait')
            assert code == 1 and 'conflict markers' in out, out
            put(X, 'textkit/__init__.py', '"""Text helpers, wrapped and titled."""\n\n\ndef slugify(text):\n    return text\n\n\n'
                'def title_case(t):\n    return t.title()\n\n\ndef wrap(t, w):\n    return [t]\n')
            code, out = run(X, 'sync', 'submit', '-m', 'X1 work', '--agent', f'clan-{n}-x', '--wait')
            assert code == 0 and 'committed' in out, out
            assert 'generated' in out and pyc in out, out
            assert on_main(pyc) is None and on_main('assets/logo.bin') == b'\x00logo by x\n'
            agree('X1')
            # the trial's lie, by hand: the file says done, the log does not. The leader refuses it.
            code, out = run(X, 'patch-data', 'tasks/X1.clan', '--set', 'status=done', '--agent', f'clan-{n}-x', '--action', 'by hand')
            assert code == 0, out
            code, out = run(X, 'sync', 'submit', '-m', 'X1 done by hand', '--agent', f'clan-{n}-x', '--wait')
            assert code == 1 and 'the clan log says' in out and 'clan task done X1' in out, out
            agree('X1')
            code, out = run(X, 'task', 'show', 'X1')
            assert '[claimed]' in out and 'task file here says done' in out, out
            code, out = run(X, 'task', 'done', 'X1', '-m', 'wrap, after a conflict')
            assert code == 0 and 'X1 is done, by you' in out and 'landed: committed' in out, out
            for task in ('X1', 'X2'):
                agree(task)
                assert log_of(task)['done'], task
            # bytecode tracked on purpose (--only), as it was on main after the trial: a clash on it no
            # longer pauses a folder, the team's copy is taken; removing it is a normal submit
            code, out = run(X, 'sync', 'submit', '--only', pyc, '-m', 'bytecode, on purpose', '--wait')
            assert code == 0 and 'committed' in out, out
            t.wait('y has the bytecode', lambda: get(Y, pyc, 'rb') == b'\x00\x01x bytecode', 30)
            put(Y, pyc, b'\x00\x01y ran python again')
            put(X, pyc, b'\x00\x01x ran python again')
            code, out = run(X, 'sync', 'submit', '--only', pyc, '-m', 'bytecode again', '--wait')
            assert code == 0 and 'committed' in out, out
            t.wait('y takes the team\'s bytecode', lambda: get(Y, pyc, 'rb') == b'\x00\x01x ran python again', 30)
            assert not ((t.status(n) or {}).get('seats', {}).get(f'clan-{n}-y') or {}).get('blocked'), t.status(n)
            assert 'took the team\'s copy of generated' in t.log(n), t.log(n)[-2000:]
            os.remove(os.path.join(X, pyc))
            code, out = run(X, 'sync', 'submit', '-m', 'no bytecode in git', '--wait')
            assert code == 0 and 'committed' in out, out
            t.wait('the bytecode is gone from main', lambda: on_main(pyc) is None, 30)
            # and GitHub's main (mirrored a moment later) tracks no generated file
            t.wait('GitHub has no bytecode', lambda: '__pycache__' not in sh(t.remote, 'git', 'ls-tree', '-r', '--name-only', 'main')
                   and on_main('tasks/X1.clan') == subprocess.run(['git', 'show', 'main:tasks/X1.clan'], cwd=t.remote,
                                                                  capture_output=True).stdout, 60)
            return 'bytecode never sent; done on a paused folder said NOT done and left the file; resolve named the binary file; the hand-made "done" was refused by the leader; log and files agree'
        step('cold-start trial: a done that did not land never shows as done', coldstart_trial)

        def one_down():
            down = 'c' if t.leader() != 'c' else 'b'
            up = 'b' if down == 'c' else 'c'
            t.stop(down)
            ms, wall = [], []
            for i in range(6):
                out, m, w = t.submit(up, f'slow-{i}.txt', f'slow {i}\n', f'slow {i}')
                ms.append(m)
                wall.append(w)
            lat[f'one member down (daemon)'] = ms
            t.start(down)
            t.wait(f'{down} catches up', lambda: t.alive(down) and t.in_sync(), 60)
            assert all(f'slow-{i}.txt' in os.listdir(t.dir(down)) for i in range(6))
            return f'{down} down: ' + lat_line('daemon', ms) + '; ' + lat_line('CLI', wall) + f'; {down} caught up after restart'
        step('one member down: commits go through GitHub (v0.3 speed)', one_down)

        def slow_github():
            # GitHub takes about a second per push; a local bare repo takes milliseconds
            hook = os.path.join(t.remote, 'hooks', 'pre-receive')
            with open(hook, 'w') as f:
                f.write('#!/bin/sh\ncat >/dev/null\nsleep 1\nexit 0\n')
            os.chmod(hook, 0o755)
            try:
                time.sleep(3)
                up = []
                for i in range(6):
                    up.append(t.submit('bc'[i % 2], f'g-up-{i}.txt', f'{i}\n', f'g up {i}')[1])
                down = 'c' if t.leader() != 'c' else 'b'
                other = 'b' if down == 'c' else 'c'
                t.stop(down)
                dn = []
                for i in range(6):
                    dn.append(t.submit(other, f'g-down-{i}.txt', f'{i}\n', f'g down {i}')[1])
                t.start(down)
                t.wait(f'{down} catches up', lambda: t.alive(down) and t.in_sync(), 60)
            finally:
                os.remove(hook)
            lat['GitHub-like 1 s push, all up (daemon)'] = up
            lat['GitHub-like 1 s push, one down (daemon)'] = dn
            return lat_line('all up', up) + '; ' + lat_line(f'{down} down', dn)
        step('latency with a 1 s push delay: all up vs one down', slow_github)

        def foreign_push():
            before = t.entries(t.leader())
            sh(t.d, 'git', 'clone', '-q', 'remote.git', 'outsider')
            o = os.path.join(t.d, 'outsider')
            sh(o, 'git', '-c', 'user.name=bot', '-c', 'user.email=bot@x', 'commit', '-q', '--allow-empty', '-m', 'noop')
            with open(os.path.join(o, 'foreign.txt'), 'w') as f:
                f.write('from a bot\n')
            sh(o, 'git', 'add', 'foreign.txt')
            sh(o, 'git', '-c', 'user.name=bot', '-c', 'user.email=bot@x', 'commit', '-q', '-m', 'bot commit')
            sh(o, 'git', 'push', '-q', 'origin', 'HEAD:main')
            t.wait('imported everywhere', lambda: all(t.read(n, 'foreign.txt') == 'from a bot\n' for n in 'abc'), 60)
            t.wait('main mirrors the log again', lambda: t.main('foreign.txt') == 'from a bot' and t.main('fast-0.txt') == 'fast 0', 30)
            after = t.entries(t.leader())
            assert after[:len(before)] == before, 'committed entries must stay'
            assert any(r.startswith('main:') for r in after), after[-3:]
            out, m, _ = t.submit('b', 'after-foreign.txt', 'x\n', 'after foreign')
            return f'imported as entry {len(after) - 1}; all {len(before)} earlier entries kept; next submit {m} ms'
        step('foreign push to main is imported, nothing committed is lost', foreign_push)

        def forged_state():
            before = t.entries(t.leader())
            o = os.path.join(t.d, 'outsider')
            tree = subprocess.run(['git', 'mktree'], cwd=o, input='', capture_output=True, text=True).stdout.strip()
            forged = json.dumps({'clan_sync': 2, 'term': 999999, 'leader': 'mallory', 'members': [['mallory', '00' * 32]],
                                 'log': {'n': 0, 'tip': 'x'}})
            c = subprocess.run(['git', '-c', 'user.name=m', '-c', 'user.email=m@x', 'commit-tree', tree, '-m', forged],
                               cwd=o, capture_output=True, text=True).stdout.strip()
            sh(o, 'git', 'push', '-q', '--force', 'origin', f'{c}:refs/clan/state')
            t0 = time.time()
            t.wait('a valid state replaces the forged one', lambda: (t.g_state() or {}).get('sig') and t.g_rev() != c, 60)
            out, m, _ = t.submit('c', 'after-forge.txt', 'y\n', 'after forge')
            after = t.entries(t.leader())
            assert after[:len(before)] == before
            st = t.g_state()
            assert st['term'] < 999999 and 'mallory' not in [m[0] for m in st['members']], st
            alarms = sum('which no member wrote' in t.log(n) for n in 'abc')
            return f'replaced after {time.time() - t0:.1f} s, term {st["term"]}; {alarms} members raised the alarm; next submit {m} ms'
        step('forged refs/clan/state does not wedge the clan', forged_state)

        def refused_push():
            hook = os.path.join(t.remote, 'hooks', 'pre-receive')
            tries = os.path.join(t.d, 'hook-tries')
            with open(hook, 'w') as f:
                f.write(f'#!/bin/sh\nwhile read old new ref; do\n  if [ "$ref" = refs/clan/state ]; then echo x >> {tries}; '
                        'echo "size limit: clan state refused by policy" >&2; exit 1; fi\ndone\nexit 0\n')
            os.chmod(hook, 0o755)
            lead = t.leader()
            t.wait('the leader sees the refusal', lambda: 'git refused the push' in t.log(lead) or 'ALARM: GitHub refused' in t.log(lead), 30)
            g_before = (t.g_state() or {})['log']['n']
            t.write('b', 'while-refused.txt', 'kept\n')
            t.cli('b', 'submit', '-m', 'while refused')
            time.sleep(6)
            stb = t.status('b')
            refused_commit = 'while-refused.txt' in sh(t.remote, 'git', 'ls-tree', '--name-only', 'main', check=False)
            assert not refused_commit
            n_tries = len(open(tries).read().split())
            alarm = [n for n in 'abc' if 'ALARM' in t.log(n) and 'refused' in t.log(n)]
            time.sleep(10)
            n_tries2 = len(open(tries).read().split())
            assert n_tries2 - n_tries <= 8, f'{n_tries2 - n_tries} pushes in 10 s: a loop' 
            os.remove(hook)
            t.wait('committed once GitHub takes it', lambda: t.main('while-refused.txt') == 'kept', 90)
            t.wait('in sync', lambda: t.in_sync(), 60)
            return (f'alarm in {alarm}; nothing committed while refused (b open: {len(stb.get("pending", []))}); '
                    f'{n_tries2 - n_tries} push attempts in 10 s while refused; committed after the hook was removed')
        step('push refused by a pre-receive hook: fast commits stop, alarm, no loss, no loop', refused_push)

        def kill9_leader():
            lead = t.leader()
            f = [n for n in 'abc' if n != lead][0]
            st0 = t.g_state()
            pid = t.p[lead].pid
            t.write(f, 'midflight.txt', 'in flight\n')
            t.cli(f, 'submit', '-m', 'mid flight')
            t.p[lead].send_signal(signal.SIGKILL)
            t.p[lead].wait(10)
            del t.p[lead]
            time.sleep(1)
            t.start(lead)
            t.wait('a leader again', lambda: t.leader(), 60)
            t.wait('the change is committed', lambda: t.main('midflight.txt') == 'in flight', 90)
            t.wait('in sync', lambda: t.in_sync(), 60)
            st1 = t.g_state()
            assert st1['term'] > st0['term'], (st0['term'], st1['term'])
            if st1['leader'] == lead:
                assert st1['nonce'] != st0['nonce'], 'a restarted member must not resume its lease'
            rids = t.entries(t.leader())
            dup = [r for r in set(rids) if rids.count(r) > 1]
            assert not dup, dup
            return f'{lead} killed; term {st0["term"]} -> {st1["term"]}, leader now {st1["leader"]} (new nonce); change committed once'
        step('kill -9 of the leader mid-flight, restart: no lease resume', kill9_leader)

        def copied_clone():
            victim = [n for n in 'abc' if n != t.leader()][0]
            shutil.copytree(t.dir(victim), os.path.join(t.d, 'copy'), symlinks=True)
            t.port['copy'] = free_port()
            # the copy's status.json names a live process: run refuses at once
            guard = sh(os.path.join(t.d, 'copy'), CLAN, 'sync', 'run', check=False, env=t.env(victim))
            assert 'already running' in guard, guard
            # without it (a copy taken while the original was stopped), the protocol must expose it
            os.remove(os.path.join(t.d, 'copy', '.git', 'clan-sync', 'status.json'))
            t.start('copy', port=t.port['copy'])
            r = t.wait('the duplicate is exposed', lambda: [n for n in (victim, 'copy') if not t.alive(n)] or None, 90)
            stopped = r[0]
            why = re.findall(r'ALARM: ([^\n]*)', t.log(stopped))
            assert why, t.log(stopped)[-2000:]
            for n in (victim, 'copy'):
                if t.alive(n):
                    t.stop(n)
                else:
                    t.p.pop(n, None)
            shutil.rmtree(os.path.join(t.d, 'copy'))
            del t.port['copy']
            t.start(victim)
            t.wait('in sync again', lambda: t.leader() and t.in_sync(), 90)
            return f'{stopped} stopped: {why[-1][:140]}'
        step('copied folder started as a second process is exposed and stops', copied_clone)

        def removed_member():
            gone = [n for n in 'abc' if n != t.leader()][-1]
            t.stop(gone)
            other = [n for n in 'abc' if n != gone][0]
            out = t.cli(other, 'remove', gone)
            assert 'no longer a member' in out, out
            assert gone not in [m[0] for m in t.g_state()['members']], t.g_state()['members']
            t.start(gone)
            t.wait(f'{gone} stops', lambda: not t.alive(gone), 60)
            t.p.pop(gone, None)
            leaders = set()
            for _ in range(30):
                leaders.add((t.g_state() or {}).get('leader'))
                time.sleep(.5)
            assert gone not in leaders, leaders
            out, m, _ = t.submit(other, 'after-remove.txt', 'z\n', 'after remove')
            msg = [l for l in t.log(gone).splitlines() if 'no longer a member' in l]
            return f'{gone} came back, saw it was removed and stopped ({msg[-1][:80] if msg else "?"}); never led; fast again: {m} ms'
        step('member removed while stopped comes back: cannot lead', removed_member)

        def leave():
            lead = t.leader()
            other = [n for n in t.p if t.alive(n) and n != lead][0]
            out = t.cli(other, 'leave', timeout=200)
            assert 'left the session' in out, out
            t.wait(f'{other} stopped', lambda: not t.alive(other), 30)
            t.p.pop(other, None)
            names = [m[0] for m in t.g_state()['members']]
            assert other not in names, names
            got, m, _ = t.submit(lead, 'after-leave.txt', 'l\n', 'after leave')
            return f'{other} left through the leader; members now {names}; {lead} alone commits in {m} ms'
        step('leave with the daemon running takes the member off the list', leave)

        def refound():
            # every member is gone for good; a human with write access starts again from GitHub's log
            old = [m[0] for m in t.g_state()['members']][0]
            for n in list(t.p):
                if t.alive(n):
                    t.stop(n)
                t.p.pop(n, None)
            n_before = (t.g_state() or {})['log']['n']
            t.clone('z')
            out = t.cli('z', 'refound', '--name', 'z', '--yes')
            assert 'Re-founded' in out, out
            t.write_peers()
            t.start('z')
            t.wait('z leads', lambda: (t.status('z') or {}).get('role') == 'L', 60)
            got, m, _ = t.submit('z', 'refounded.txt', 'again\n', 'after refound')
            assert t.read('z', 'fast-0.txt') == 'fast 0\n', 'the old log is kept'
            # an old member that comes back finds out and stops, without touching the new session
            t.start(old)
            t.wait(f'{old} stops', lambda: not t.alive(old), 60)
            t.p.pop(old, None)
            assert 're-founded' in t.log(old), t.log(old)[-1500:]
            t.wait('the new session goes on', lambda: (t.g_state() or {}).get('members') == [['z', t.pubkey('z')]], 10)
            got, m2, _ = t.submit('z', 'refounded2.txt', 'again 2\n', 'after a came back')
            return f'z re-founded from {n_before} entries, committed in {m} ms; old member {old} stopped on its own; z went on ({m2} ms)'
        step('rule 11: re-found after every member is gone; an old member that returns stops', refound)

        def v03_refusals():
            d = tempfile.mkdtemp(prefix='clan-sync-v03-', dir=t.d)
            sh(d, 'git', 'init', '-q', '--bare', '-b', 'main', 'r.git')
            sh(d, 'git', 'clone', '-q', 'r.git', 'x')
            x = os.path.join(d, 'x')
            sh(x, 'git', '-c', 'user.name=x', '-c', 'user.email=x@x', 'commit', '-q', '--allow-empty', '-m', 'i')
            sh(x, 'git', 'push', '-q', 'origin', 'HEAD:main')
            # a v0.3 session on the remote: a note in refs/clan/session
            tree = subprocess.run(['git', 'mktree'], cwd=x, input='', capture_output=True, text=True).stdout.strip()
            c = subprocess.run(['git', '-c', 'user.name=x', '-c', 'user.email=x@x', 'commit-tree', tree, '-m',
                                '{"n": 1, "id": "abc", "members": {}}'], cwd=x, capture_output=True, text=True).stdout.strip()
            sh(x, 'git', 'push', '-q', 'origin', f'{c}:refs/clan/session')
            e = dict(t.env('a'))
            r1 = sh(x, CLAN, 'sync', 'create', '--name', 'x', check=False, env=e)
            assert 'v0.3' in r1, r1
            os.makedirs(os.path.join(x, '.git', 'clan-sync'), exist_ok=True)
            json.dump({'me': 'x', 'rev': c, 's': {}}, open(os.path.join(x, '.git', 'clan-sync', 'session.json'), 'w'))
            r2 = sh(x, CLAN, 'sync', 'run', check=False, env=e)
            assert 'v0.3' in r2, r2
            import base64, zlib
            old_ticket = base64.urlsafe_b64encode(zlib.compress(json.dumps({'ep': 'x', 'k': 'k', 'id': 'i'}).encode(), 9)).decode()
            os.remove(os.path.join(x, '.git', 'clan-sync', 'session.json'))
            r3 = sh(x, CLAN, 'sync', 'join', old_ticket, '--name', 'x', check=False, env=e)
            assert 'v0.3' in r3, r3
            out = 'create, run and join refuse v0.3 by name'
            if os.path.exists(PYTOOL) and shutil.which('uv'):
                py = subprocess.run(['uv', 'run', '-q', '--script', PYTOOL, 'create', '--name', 'p'], cwd=t.dir('a'),
                                    env=BASE_ENV, capture_output=True, text=True, timeout=120)
                if 'No solution' not in py.stderr and 'offline' not in py.stderr.lower():
                    assert py.returncode != 0 and 'already has a session' in py.stdout + py.stderr, py.stdout + py.stderr
                    out += '; Python clansync create refuses the v0.5 repo'
            return out
        step('v0.3 sessions, tickets and Python clansync are refused cleanly', v03_refusals)

        def stale_clone_join():
            """A clone made before the latest commits reached GitHub joins: it gets them (they once looked deleted)."""
            u = Team(('p', 'q'))
            try:
                u.cli('p', 'create', '--name', 'p', '--budget', '0')
                u.write_peers()
                u.start('p')
                u.wait('p leads', lambda: (u.status('p') or {}).get('role') == 'L', 60)
                for i in range(3):
                    u.submit('p', f'new-{i}.txt', f'new {i}\n', f'new {i}')
                u.wait('on GitHub', lambda: u.main('new-2.txt') == 'new 2', 60)
                r = u.join('p', 'q')            # q's clone has only the first commit
                u.start('q')
                u.write_peers()
                u.wait('q has every file', lambda: u.in_sync(['p', 'q']) and u.read('q', 'new-2.txt') == 'new 2\n', 60)
                st = sh(u.dir('q'), 'git', 'status', '--short')
                assert st.strip() == '', st
                assert 'PAUSED' not in u.log('q'), u.log('q')
                return f'{r}; q got new-0..2.txt; git status clean'
            finally:
                u.close()
        step('a clone older than GitHub joins and gets every file', stale_clone_join)

        def hand_commits():
            """A git commit made by hand, while stopped or running, is undone with its edits kept; they go with the next submit."""
            u = Team(('h', 'k'))
            try:
                u.cli('h', 'create', '--name', 'h', '--budget', '0')
                u.write_peers()
                u.start('h')
                u.wait('h leads', lambda: (u.status('h') or {}).get('role') == 'L', 60)
                r = u.join('h', 'k')
                u.start('k')
                u.write_peers()
                u.submit('h', 'a.txt', 'a\n', 'a')
                u.wait('k has a', lambda: u.in_sync(['h', 'k']) and u.read('k', 'a.txt') == 'a\n', 60)
                who = dict(BASE_ENV, GIT_AUTHOR_NAME='k', GIT_AUTHOR_EMAIL='k@x', GIT_COMMITTER_NAME='k', GIT_COMMITTER_EMAIL='k@x')
                commit = lambda f: (u.write('k', f, f + '\n'), sh(u.dir('k'), 'git', 'add', f),
                                    sh(u.dir('k'), 'git', 'commit', '-qm', 'by hand: ' + f, env=who))
                # stopped: k commits by hand while h moves on
                u.stop('k')
                commit('mine.txt')
                u.submit('h', 'b.txt', 'b\n', 'b')
                u.start('k')
                u.wait('k gets b and keeps mine.txt', lambda: u.in_sync(['h', 'k']) and u.read('k', 'b.txt') == 'b\n', 60)
                st = sh(u.dir('k'), 'git', 'status', '--short')
                assert st == '?? mine.txt', st
                # running: k commits by hand, then main moves
                commit('run.txt')
                u.submit('h', 'c.txt', 'c\n', 'c')
                u.wait('k gets c', lambda: u.in_sync(['h', 'k']) and u.read('k', 'c.txt') == 'c\n', 60)
                st = sh(u.dir('k'), 'git', 'status', '--short')
                assert sorted(st.splitlines()) == ['?? mine.txt', '?? run.txt'], st
                u.submit('k', 'mine.txt', 'mine.txt\n', 'send what was committed by hand')
                u.wait('h has both', lambda: u.read('h', 'mine.txt') == 'mine.txt\n' and u.read('h', 'run.txt') == 'run.txt\n', 60)
                # --wait answers once the folder shows the commit
                st = sh(u.dir('k'), 'git', 'status', '--short')
                assert st == '', st
                assert 'PAUSED' not in u.log('k'), u.log('k')
                assert u.log('k').count('made by hand') == 2, u.log('k')
                return f'{r}; 2 hand commits undone, edits kept and sent; never paused'
            finally:
                u.close()
        step('a git commit made by hand is undone, its edits kept', hand_commits)

        bad = [n for n in 'abc' if re.search(r'panicked|RUST_BACKTRACE', t.log(n))]
        assert not bad, bad
        print('\nLATENCY')
        for k, xs in lat.items():
            print('  ' + lat_line(k, xs))
        print(f'\nALL {len(results)} STEPS PASSED')
    finally:
        t.close()


if __name__ == '__main__':
    main()
