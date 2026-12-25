#!/usr/bin/env python3
"""Check the Ziren dependency pin.

All shared Ziren dependencies must use one repository and one rev, branch, or
tag, and Cargo.lock must resolve them to a single commit.
"""
from pathlib import Path
import tomllib
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
REF_KEYS = ('rev', 'branch', 'tag')


def git_ref(dep):
    for key in REF_KEYS:
        if key in dep:
            return key, dep[key]
    return None, None


def check_pin(root=ROOT):
    manifest = tomllib.loads((root / 'Cargo.toml').read_text())
    dependencies = manifest['workspace']['dependencies']
    reference = dependencies['zkm-prover']
    repository = reference['git']
    expected = {
        'zkm-pcs', 'zkm-prover', 'zkm-core-machine', 'zkm-core-executor',
        'zkm-recursion-core', 'zkm-primitives',
    }
    actual = {name for name, dep in dependencies.items()
              if isinstance(dep, dict) and dep.get('git') == repository}
    if not expected.issubset(actual):
        raise ValueError('shared Ziren workspace dependencies are missing or use another repository')
    refs = {name: git_ref(dependencies[name]) for name in actual}
    if len(set(refs.values())) != 1:
        raise ValueError(f'shared Ziren dependencies disagree on rev/branch: {refs}')
    key, value = next(iter(refs.values()))
    if key == 'rev' and (len(value) != 40 or any(c not in '0123456789abcdef' for c in value)):
        raise ValueError('Ziren revision must be a full lowercase Git commit ID')
    resolved = tomllib.loads((root / 'Cargo.lock').read_text())
    commits = {}
    for package in resolved['package']:
        source = package.get('source', '')
        if source.startswith('git+' + repository + '?'):
            parsed = urlsplit(source[4:])
            commits.setdefault(parsed.fragment, []).append(package['name'])
    if len(commits) != 1:
        raise ValueError(f'Cargo.lock resolves shared Ziren dependencies to several commits: {sorted(commits)}')
    commit = next(iter(commits))
    if key == 'rev' and commit != value:
        raise ValueError('Cargo.lock differs from the shared Ziren rev')
    if not actual.issubset(commits[commit]):
        raise ValueError('Cargo.lock does not resolve all shared Ziren dependencies')
    check_guests(root, repository, key, value)
    return f'{key}={value} (lock commit {commit})'


def check_guests(root, repository, key, value):
    """Every guest pins the same Ziren and links one `zkm-zkvm` and one `zkm-lib`.

    The precompile patches name Ziren by a tag or by its default branch. Unless
    the guest's manifest sends them to the pinned revision, each links its own
    copy of `zkm-lib`.
    """
    for manifest_path in sorted((root / 'guest').glob('*/Cargo.toml')):
        guest = manifest_path.parent.name
        manifest = tomllib.loads(manifest_path.read_text())
        pins = [manifest['dependencies']['zkm-zkvm']]
        for source, patches in manifest.get('patch', {}).items():
            if urlsplit(source).path.replace('//', '/').removesuffix('.git') == urlsplit(repository).path.removesuffix('.git'):
                pins += [patches[name] for name in ('zkm-zkvm', 'zkm-lib') if name in patches]
        if len(pins) != 3:
            raise ValueError(f'guest/{guest} does not patch zkm-zkvm and zkm-lib to the pinned Ziren')
        for dep in pins:
            if git_ref(dep) != (key, value):
                raise ValueError(f'guest/{guest} names another Ziren than the workspace: {git_ref(dep)}')
        resolved = tomllib.loads((manifest_path.parent / 'Cargo.lock').read_text())
        for name in ('zkm-zkvm', 'zkm-lib'):
            copies = [p for p in resolved['package'] if p['name'] == name]
            if len(copies) != 1:
                raise ValueError(f'guest/{guest}/Cargo.lock holds {len(copies)} packages named {name}: a guest links exactly one')


if __name__ == '__main__':
    print(f'Shared Ziren dependency pin verified: {check_pin()}')
