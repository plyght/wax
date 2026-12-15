"""macOS: python3 benchmark-local.py BEFORE AFTER (requires a populated Wax cache)."""

import json
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
import time


def fixture(home, source):
    cache = home / '.wax/cache'
    cache.mkdir(parents=True)
    for name in ('formulae.json', 'casks.json', 'formulae.bin', 'casks.bin'):
        if name.endswith('.json') or (source / name).is_file():
            shutil.copy2(source / name, cache / name)
    meta = json.loads((source / 'metadata.json').read_text())
    meta['last_updated'] = int(time.time())  # Don't refresh an old snapshot.
    (cache / 'metadata.json').write_text(json.dumps(meta))
    versions = {f['name']: f['versions']['stable']
                for f in json.loads((cache / 'formulae.json').read_text())}
    (home / '.local/wax/Cellar/mole' / versions['mole']).mkdir(parents=True)
    cellar = home / 'Cellar'
    state = {}
    for name in sorted(versions)[:100]:
        (cellar / name / versions[name]).mkdir(parents=True)
        state[name] = dict(name=name, version=versions[name], platform='fixture',
                           install_date=0, install_mode='global')
    if len(state) < 100:
        sys.exit('Need at least 100 formulae in the local cache')

    env = dict(HOME=str(home), TMPDIR=str(home), WAX_CACHE_DIR=str(cache),
               WAX_TEST_CELLAR=str(cellar), PATH=os.environ['PATH'], CI='1',
               GIT_ALLOW_PROTOCOL='file', GIT_CONFIG_NOSYSTEM='1')
    origin = home / 'origin'
    (origin / 'Formula').mkdir(parents=True)
    (origin / 'Formula/example.rb').write_text('''class Example < Formula
  url "https://example.invalid/example-1.0.tar.gz"
  version "1.0"
  sha256 "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  def install
    bin.install "example"
  end
end
''')

    def git(*args):
        subprocess.run(['git', *args], cwd=origin, env=env, check=True)

    git('init', '-q', '-b', 'main')
    git('add', 'Formula')
    git('-c', 'user.name=Wax', '-c', 'user.email=wax@example.invalid',
        'commit', '-qm', 'fixture')
    taps = {}
    for i in range(7):
        user = f'fixture{i}'
        spec = f'{user}/tinycast'
        path = home / '.wax/taps' / spec
        git('clone', '-q', str(origin), str(path))
        taps[spec] = dict(full_name=spec, path=str(path),
                          kind={'GitHub': dict(user=user, repo='tinycast')})
    (home / '.wax/taps.json').write_text(json.dumps(taps))
    return env, state, versions['mole']


def benchmark(source, *binaries):
    sides = [fixture(Path.cwd() / side, Path(source)) for side in ('A', 'B')]
    _, state, version = sides[0]
    rows = [f"{name} {pkg['version']}" for name, pkg in state.items()]
    cases = {
        'search mole': 'mole', 'info mole': version,
        'upgrade --dry-run mole': version,
        'install --user --dry-run nginx': 'install plan',
        'deps nginx --tree': 'pcre2', 'uses pcre2': 'nginx',
        'tap list': 'fixture6/tinycast', 'search example': 'fixture0/tinycast/example',
        'list': '\n'.join(rows), 'provenance inspect git': shutil.which('git'),
    }
    print('ms, n=5 per side, median/min/max (list cold, other queries warmed)')
    for cmd, marker in cases.items():
        samples = [[], []]
        expected = None
        for i in range(6):  # One untimed warmup per side.
            for side in ((0, 1) if i % 2 == 0 else (1, 0)):
                env = sides[side][0]
                home = Path(env['HOME'])
                installed = home / '.wax/installed.json'
                if cmd == 'list':
                    installed.unlink(missing_ok=True)
                elif cmd.startswith('provenance '):
                    installed.write_text(json.dumps(state))
                start = time.perf_counter()
                p = subprocess.run([binaries[side], *cmd.split()], cwd=home, env=env,
                                   capture_output=True, text=True, stdin=subprocess.DEVNULL,
                                   timeout=60)
                ms = (time.perf_counter() - start) * 1000
                out = p.stdout.replace(str(home), '$HOME')
                if p.returncode or p.stderr or marker not in out:
                    sys.exit(f'{p.args} exit={p.returncode}: {p.stderr} {out[:500]}')
                if cmd == 'tap list' or cmd.startswith('install '):  # Unordered entries.
                    out = '\n'.join(sorted(out.splitlines()))
                if expected is None:
                    expected = out
                if out != expected:
                    sys.exit(f'{p.args}: output mismatch: {out[:300]!r} vs {expected[:300]!r}')
                if i:
                    samples[side].append(ms)
        print(f'{cmd:32}', *(f'{label} {median(s):.1f}/{min(s):.1f}/{max(s):.1f}'
                              for label, s in zip('AB', samples)), flush=True)


if __name__ == '__main__':
    if sys.platform != 'darwin' or len(sys.argv) != 3:
        sys.exit(__doc__)
    cache = Path(os.getenv('WAX_CACHE_DIR', Path.home() / '.wax/cache')).resolve()
    # Sandbox setup and all child processes once, outside the timers.
    profile = '''(version 1) (allow default) (deny network*) (deny file-write*)
        (allow file-write* (subpath (param "ROOT")) (literal "/dev/null"))
        (deny file-read* (subpath "/opt/homebrew/Cellar") (subpath "/usr/local/Cellar")
                         (subpath "/opt/homebrew/Caskroom") (subpath "/usr/local/Caskroom"))'''
    with TemporaryDirectory() as tmp:
        root = str(Path(tmp).resolve())
        python = subprocess.check_output(['xcrun', '--find', 'python3'], text=True).strip()
        # Avoid /usr/bin/git's xcrun shim writing its own cache outside the sandbox.
        git = subprocess.check_output(['xcrun', '--find', 'git'], text=True).strip()
        sys.exit(subprocess.call([
            '/usr/bin/sandbox-exec', '-D', f'ROOT={root}', '-p', profile,
            python, '-IB', '-c', 'import runpy,sys; runpy.run_path(sys.argv[1])["benchmark"](*sys.argv[2:])',
            Path(__file__).resolve(), cache, *(Path(b).resolve() for b in sys.argv[1:]),
        ], cwd=root, env=dict(PATH=f'{Path(git).parent}:/usr/bin:/bin', HOME=root, TMPDIR=root)))
