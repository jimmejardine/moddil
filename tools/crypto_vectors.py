"""Generates `mods/crypto/api-tests/src/wycheproof.moddil`, the known-answer cases the crypto
mod's public-key API is checked against, from Project Wycheproof's test vectors at one pinned
commit: ECDSA over P-256 and P-384 (r||s and DER signatures), RSA PKCS #1 v1.5 and PSS (2048
bits, SHA-256) and PKCS #1 v1.5 signatures made (SHA-256, -384 and -512), ML-KEM-768 and
ML-DSA-65 (with contexts, and signing external mus). Their FIPS 203 and NIST ACVP groups are NIST's
known answers: keys made from seeds.

The files are downloaded from github.com/C2SP/wycheproof into `target/wycheproof/<commit>`, and
each must have the SHA-256 recorded here. ECDSA's and RSA's are kept whole; the post-quantum
ones are capped (one case of each result and set of flags, and the first few valid ones), so the generated file stays a few hundred KB.

    python tools/crypto_vectors.py                # downloads the pinned files
    python tools/crypto_vectors.py --dir <a directory with the files>

Each constant is groups separated by `/`, each group records separated by `;`, each record
fields separated by `:`. The first record of a group is what its cases share (a key); a case's
fields are its Wycheproof tcId, then bytes in hex, then its result: `v` (valid), `i` (invalid)
or `a` (acceptable: either passes).
"""
import argparse
import hashlib
import json
import os
import subprocess
import sys
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, 'mods', 'crypto', 'api-tests', 'src', 'wycheproof.moddil')
COMMIT = 'cb2308fa39a7451e03405ef4796d62dc9924d82d'
FILES = {
    'ecdsa_secp256r1_sha256_p1363_test.json': 'c60de693930e386c3a5472d08081623ef8504decc54b38ac01ec6b2a2575c986',
    'ecdsa_secp384r1_sha384_p1363_test.json': 'e27344bf6daae75fa19663620883809f91c79fc4b4420eff9eae8036b34476be',
    'ecdsa_secp256r1_sha256_test.json': '182db4f3e230f6f9fa9f800d2a614dede30284b8e8438bbfe1171905402e9332',
    'ecdsa_secp384r1_sha384_test.json': '8a5b3ae1760975143414811f13588c24d951d9d8c904195087ba327591dfe9cc',
    'rsa_signature_2048_sha256_test.json': '94a917b01ff50fb874cfc05bf29b4af44868d944a6558201cf18380da93fb393',
    'rsa_pss_2048_sha256_mgf1_32_test.json': '7f6efafc160f4816b96cbf1c12188a31051d7e3f001e27505d9edb5f2a0e325c',
    'rsa_pkcs1_2048_sig_gen_test.json': '587b3d27d3429f2118cb02818da4d08eb3f36f50c747939eb550fae4337ccbf0',
    'mlkem_768_test.json': 'c59c067ae794c343df575dd90f6f7458f51881b11a22d6e9d8677c8d9ee21e90',
    'mlkem_768_keygen_seed_test.json': 'fde5abe284396f4cb3c4610b90d680f0b57782e94c3365c97aee59e24881ebe4',
    'mlkem_768_encaps_test.json': '9d4381f94c40853bba430245b94968b7390d9175aacd9f1ae4e250a71c78b713',
    'mlkem_768_semi_expanded_decaps_test.json': 'e4438ab7d4dd7b6ace7165e45aeed4403082f981f86300c8369f69d3d071060a',
    'mldsa_65_verify_test.json': '1ca235f61928421a173a171780beb00264ae9155dc33c52a11e1766cc7979034',
    'mldsa_65_sign_seed_test.json': 'e26b2bb9ab8d45ed570ba6828c7e40b6fa3e1545bb8bc2c449c77531760133e0',
}
WIDTH = 96  # the layout's line width
RESULT = {'valid': 'v', 'invalid': 'i', 'acceptable': 'a'}
VALID_KEPT = 3  # the valid cases a capped file keeps besides one of each kind


def fetch(dest):
    os.makedirs(dest, exist_ok=True)
    for name in FILES:
        path = os.path.join(dest, name)
        if not os.path.exists(path):
            url = f'https://raw.githubusercontent.com/C2SP/wycheproof/{COMMIT}/testvectors_v1/{name}'
            req = urllib.request.Request(url, headers={'User-Agent': 'moddil-tools'})
            with urllib.request.urlopen(req) as r, open(path, 'wb') as h:
                h.write(r.read())
    return dest


def load(src, name):
    """The test file `name`, after its hash is checked."""
    with open(os.path.join(src, name), 'rb') as h:
        data = h.read()
    got = hashlib.sha256(data).hexdigest()
    if got != FILES[name]:
        sys.exit(f'{name}: SHA-256 {got}, not the pinned {FILES[name]}')
    return json.loads(data)


def kind(t):
    """What makes a case one of a kind: its result, its flags, and for ML-DSA whether it gives a
    message (or only its mu) and how long its context is: none, some, 255 bytes or more."""
    ctx = len(t.get('ctx', '')) // 2
    return (t['result'], tuple(sorted(t.get('flags', []))), 'msg' in t, min(ctx, 1) + (ctx >= 255))


def capped(tests):
    """One case of each kind, and the first few valid ones."""
    seen = set()
    valid = 0
    out = []
    for t in tests:
        k = kind(t)
        if k in seen and not (t['result'] == 'valid' and valid < VALID_KEPT):
            continue
        seen.add(k)
        valid += t['result'] == 'valid'
        out.append(t)
    return out


def unseen(tests, seen):
    """The cases of kinds not in `seen`, one of each; `seen` takes their kinds."""
    out = []
    for t in tests:
        if kind(t) not in seen:
            seen.add(kind(t))
            out.append(t)
    return out


def case(t, *fields):
    return ':'.join([str(t['tcId'])] + [t.get(f, '') for f in fields] + [RESULT[t['result']]])


def signatures(doc, key):
    """ECDSA's and RSA's: each group its key, then each case its message and signature."""
    return '/'.join(';'.join([key(g)] + [case(t, 'msg', 'sig') for t in g['tests']])
                    for g in doc['testGroups'])


def rsa_sign(doc):
    """Each group its private key (PKCS #8) and its hash's bits, then each case its message and
    the signature it makes, capped; groups of hashes the API does not sign with are left out."""
    groups = []
    for g in doc['testGroups']:
        bits = {'SHA-256': '256', 'SHA-384': '384', 'SHA-512': '512'}.get(g['sha'])
        if bits:
            tests = capped(g['tests'])[:2]
            groups.append(';'.join([g['privateKeyPkcs8'] + ':' + bits] + [case(t, 'msg', 'sig') for t in tests]))
    return '/'.join(groups)


def ml_kem(doc):
    """Each case its seed, its encapsulation key, a ciphertext and the secret it holds."""
    tests = capped([t for g in doc['testGroups'] for t in g['tests']])
    return ';'.join([''] + [case(t, 'seed', 'ek', 'c', 'K') for t in tests])


def ml_kem_keygen(doc):
    """Each case its seed and the two keys it makes."""
    tests = capped([t for g in doc['testGroups'] for t in g['tests']])
    return ';'.join([''] + [case(t, 'seed', 'ek', 'dk') for t in tests])


def ml_kem_encaps(doc):
    """Each case an encapsulation key, which is taken if the case is valid."""
    tests = capped([t for g in doc['testGroups'] for t in g['tests']])
    return ';'.join([''] + [case(t, 'ek') for t in tests])


def ml_kem_decaps(doc):
    """Each case an expanded decapsulation key, a ciphertext and the secret it holds."""
    tests = capped([t for g in doc['testGroups'] for t in g['tests']])
    return ';'.join([''] + [case(t, 'dk', 'c', 'K') for t in tests])


def ml_dsa_verify(doc):
    """Each group its public key, then each case its message, context and signature."""
    groups = []
    for g in doc['testGroups']:
        tests = capped(g['tests'])
        if tests:
            groups.append((g['publicKey'], tests))
    kept = []
    seen = set()
    for pk, tests in groups:
        tests = unseen(tests, seen)
        if tests:
            kept.append(';'.join([pk] + [case(t, 'msg', 'ctx', 'sig') for t in tests]))
    return '/'.join(kept)


def ml_dsa_sign(doc, mu):
    """Each group its seed and the public key it makes, then each case its message, context and
    mu (its signature, deterministic, is not what the API makes, hedged, and the verify file has
    the same), or with `mu`, the cases that give only a mu (FIPS 204's internal interface, NIST's
    ACVP among them): their mu and signature. One case of each kind is kept, and the groups of the
    cases kept; with the message cases, the groups whose seed is of the wrong length, which makes
    no key."""
    out = []
    seen = set()
    for g in doc['testGroups']:
        seed = g['privateSeed']
        if len(seed) != 64:
            if not mu:
                out.append(seed + ':')
            continue
        tests = unseen([t for t in g['tests'] if ('msg' not in t) == mu], seen)
        fields = ('mu', 'sig') if mu else ('msg', 'ctx', 'mu')
        if tests:
            out.append(';'.join([seed + ':' + g['publicKey']] + [case(t, *fields) for t in tests]))
    return '/'.join(out)


def wrap(text, first, indent):
    """A string literal of `text` after `first` columns of its line, broken with `\\`
    continuations indented `indent` to fit the line width (as `tools/grapheme_data.py` writes)."""
    assert ' ' not in text
    parts = []
    room = WIDTH - first - 2
    while True:
        parts.append(text[:room])
        text = text[room:]
        room = WIDTH - indent - 2
        if not text:
            break
    lines = []
    for i, p in enumerate(parts):
        end = '\\' if i + 1 < len(parts) else '"'
        lines.append(('"' if i == 0 else ' ' * indent) + p + end)
    return '\n'.join(lines)


def generate(args):
    src = args.dir or fetch(os.path.join(ROOT, 'target', 'wycheproof', COMMIT))
    point = lambda g: g['publicKey']['uncompressed']
    spki = lambda g: g['publicKeyDer']
    consts = [
        ('ECDSA_P256', 'ecdsa_secp256r1_sha256_p1363_test.json', 'ECDSA P-256, SHA-256, r||s; keys as points', lambda d: signatures(d, point)),
        ('ECDSA_P384', 'ecdsa_secp384r1_sha384_p1363_test.json', 'ECDSA P-384, SHA-384, r||s', lambda d: signatures(d, point)),
        ('ECDSA_P256_DER', 'ecdsa_secp256r1_sha256_test.json', 'ECDSA P-256, SHA-256, DER', lambda d: signatures(d, point)),
        ('ECDSA_P384_DER', 'ecdsa_secp384r1_sha384_test.json', 'ECDSA P-384, SHA-384, DER', lambda d: signatures(d, point)),
        ('RSA_PKCS1', 'rsa_signature_2048_sha256_test.json', 'RSA PKCS #1 v1.5, SHA-256; keys as SPKI', lambda d: signatures(d, spki)),
        ('RSA_PSS', 'rsa_pss_2048_sha256_mgf1_32_test.json', 'RSA PSS, SHA-256, salt of 32', lambda d: signatures(d, spki)),
        ('RSA_SIGN', 'rsa_pkcs1_2048_sig_gen_test.json', 'RSA PKCS #1 v1.5 signing: key, hash bits', rsa_sign),
        ('ML_KEM', 'mlkem_768_test.json', 'ML-KEM-768: seed, ek, ciphertext, secret', ml_kem),
        ('ML_KEM_KEYGEN', 'mlkem_768_keygen_seed_test.json', 'ML-KEM-768 keygen (FIPS 203): seed, ek, dk', ml_kem_keygen),
        ('ML_KEM_ENCAPS', 'mlkem_768_encaps_test.json', 'ML-KEM-768 encapsulation keys', ml_kem_encaps),
        ('ML_KEM_DECAPS', 'mlkem_768_semi_expanded_decaps_test.json', 'ML-KEM-768: dk, ciphertext, secret', ml_kem_decaps),
        ('ML_DSA_VERIFY', 'mldsa_65_verify_test.json', 'ML-DSA-65: key, then message, context, signature', ml_dsa_verify),
        ('ML_DSA_SIGN', 'mldsa_65_sign_seed_test.json', 'ML-DSA-65: seed and key, then message, context, mu', lambda d: ml_dsa_sign(d, False)),
        ('ML_DSA_SIGN_MU', 'mldsa_65_sign_seed_test.json', 'ML-DSA-65: seed and key, then mu, signature', lambda d: ml_dsa_sign(d, True)),
    ]
    lines = [
        f'//! Project Wycheproof\'s test vectors (github.com/C2SP/wycheproof, commit {COMMIT[:12]},',
        '//! Apache-2.0), generated by `tools/crypto_vectors.py`: do not edit. Each constant is',
        '//! groups separated by `/`, of records separated by `;`, of fields separated by `:`: a',
        '//! group\'s first record is what its cases share, and a case is its tcId, then bytes in hex,',
        '//! then its result (`v` valid, `i` invalid, `a` acceptable).',
        '',
    ]
    total = 0
    for name, file, doc, make in consts:
        text = make(load(src, file))
        total += len(text)
        lines.append(f'/// {doc} (`{file}`).')
        lines.append(f'pub(mod) const {name}: &str = {wrap(text, 30 + len(name), 4)};')
        lines.append('')
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, 'w', encoding='utf-8', newline='\n') as h:
        h.write('\n'.join(lines))
    if not args.no_fmt:
        subprocess.run(['cargo', 'run', '-q', '-p', 'moddil-cli', '--', 'fmt', OUT], cwd=ROOT, check=True)
    print(f'{len(consts)} files, {total // 1024} KB of cases')


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('--dir', help='a directory with the files, instead of downloading them')
    p.add_argument('--no-fmt', action='store_true', help='leave the output unformatted')
    sys.exit(generate(p.parse_args()))


if __name__ == '__main__':
    main()
