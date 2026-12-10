#!/usr/bin/env python3
"""Reference oracle for the secrets vault's known-answer vectors.

An independent implementation of the construction in
`src-tauri/src/vault/format.rs` (docs/secrets-vault.md), written from the
specifications and not from the Rust: SHA-256 and HMAC come from the Python
standard library, HKDF is RFC 5869 spelled out below, and ChaCha20-Poly1305 is
RFC 8439 spelled out below and checked against the RFC's own test vector (2.8.2)
before anything is generated. It writes `v1.json`, which the Rust test
`vault::kat_tests` reads and compares byte for byte.

Python is allowed here only as a reference oracle that Rust tests compare
against; nothing ships it. Run from the repository root:

    python3 -I src-tauri/testdata/vault/gen_vectors.py > src-tauri/testdata/vault/v1.json
"""

import hashlib
import hmac
import json
import struct


# ---- RFC 8439 ChaCha20 and Poly1305 -------------------------------------


def _rotl(v, n):
    return ((v << n) & 0xFFFFFFFF) | (v >> (32 - n))


def _quarter(s, a, b, c, d):
    s[a] = (s[a] + s[b]) & 0xFFFFFFFF
    s[d] = _rotl(s[d] ^ s[a], 16)
    s[c] = (s[c] + s[d]) & 0xFFFFFFFF
    s[b] = _rotl(s[b] ^ s[c], 12)
    s[a] = (s[a] + s[b]) & 0xFFFFFFFF
    s[d] = _rotl(s[d] ^ s[a], 8)
    s[c] = (s[c] + s[d]) & 0xFFFFFFFF
    s[b] = _rotl(s[b] ^ s[c], 7)


def chacha20_block(key, counter, nonce):
    state = (
        [0x61707865, 0x3320646E, 0x79622D32, 0x6B206574]
        + list(struct.unpack("<8L", key))
        + [counter]
        + list(struct.unpack("<3L", nonce))
    )
    work = list(state)
    for _ in range(10):
        _quarter(work, 0, 4, 8, 12)
        _quarter(work, 1, 5, 9, 13)
        _quarter(work, 2, 6, 10, 14)
        _quarter(work, 3, 7, 11, 15)
        _quarter(work, 0, 5, 10, 15)
        _quarter(work, 1, 6, 11, 12)
        _quarter(work, 2, 7, 8, 13)
        _quarter(work, 3, 4, 9, 14)
    return struct.pack("<16L", *[(w + s) & 0xFFFFFFFF for w, s in zip(work, state)])


def chacha20_xor(key, counter, nonce, data):
    out = bytearray()
    for i in range(0, len(data), 64):
        block = chacha20_block(key, counter + i // 64, nonce)
        chunk = data[i : i + 64]
        out += bytes(a ^ b for a, b in zip(chunk, block))
    return bytes(out)


def poly1305(key, msg):
    r = int.from_bytes(key[:16], "little") & 0x0FFFFFFC0FFFFFFC0FFFFFFC0FFFFFFF
    s = int.from_bytes(key[16:], "little")
    p = (1 << 130) - 5
    acc = 0
    for i in range(0, len(msg), 16):
        block = msg[i : i + 16] + b"\x01"
        acc = ((acc + int.from_bytes(block, "little")) * r) % p
    return ((acc + s) & ((1 << 128) - 1)).to_bytes(16, "little")


def _pad16(x):
    return b"\x00" * ((16 - len(x) % 16) % 16)


def aead_seal(key, nonce, aad, plaintext):
    otk = chacha20_block(key, 0, nonce)[:32]
    ct = chacha20_xor(key, 1, nonce, plaintext)
    mac_data = (
        aad + _pad16(aad) + ct + _pad16(ct) + struct.pack("<QQ", len(aad), len(ct))
    )
    return ct + poly1305(otk, mac_data)


# ---- RFC 5869 HKDF-SHA256 ------------------------------------------------


def hkdf_sha256(salt, ikm, info, length):
    prk = hmac.new(salt, ikm, hashlib.sha256).digest()
    out, t, i = b"", b"", 1
    while len(out) < length:
        t = hmac.new(prk, t + info + bytes([i]), hashlib.sha256).digest()
        out += t
        i += 1
    return out[:length]


# ---- self-check against the RFCs ----------------------------------------


def self_check():
    # RFC 8439 2.8.2
    key = bytes(range(0x80, 0xA0))
    nonce = bytes.fromhex("070000004041424344454647")
    aad = bytes.fromhex("50515253c0c1c2c3c4c5c6c7")
    plain = (
        b"Ladies and Gentlemen of the class of '99: If I could offer you only one "
        b"tip for the future, sunscreen would be it."
    )
    sealed = aead_seal(key, nonce, aad, plain)
    assert sealed[-16:].hex() == "1ae10b594f09e26a7e902ecbd0600691", sealed[-16:].hex()
    assert sealed[:16].hex() == "d31a8d34648e60db7b86afbc53ef7ec2"
    # RFC 5869 A.1
    okm = hkdf_sha256(
        bytes.fromhex("000102030405060708090a0b0c"),
        bytes.fromhex("0b" * 22),
        bytes.fromhex("f0f1f2f3f4f5f6f7f8f9"),
        42,
    )
    assert okm.hex() == (
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf"
        "34007208d5b887185865"
    )


# ---- the vault's construction -------------------------------------------

DOMAIN_REPO = b"gitpulse-vault/v1/repo\x00"
DOMAIN_FILE_KEY = b"gitpulse-vault/v1/file-key\x00"
DOMAIN_FILE_AAD = b"gitpulse-vault/v1/file-aad\x00"
# The version-1 master wrap (Keychain KEK), kept only to make the fixture the
# Rust test proves is refused and never replaced.
EARLIER_DOMAIN_MASTER_KEY = b"gitpulse-vault/v1/master-key\x00"
EARLIER_DOMAIN_MASTER_AAD = b"gitpulse-vault/v1/master-aad\x00"
# The version-2 master wrap (Secure Enclave ECDH).
DOMAIN_MASTER_SALT = b"gitpulse-vault/v2/master-salt\x00"
DOMAIN_MASTER_KEY = b"gitpulse-vault/v2/master-key\x00"
DOMAIN_MASTER_AAD = b"gitpulse-vault/v2/master-aad\x00"


def repo_id(anchor):
    return hashlib.sha256(DOMAIN_REPO + anchor.encode()).digest()[:16]


def seal_file(master, repo, file_id, version, created_at, kind, name, content, salt, nonce):
    nm = name.encode()
    plain = bytes([kind]) + struct.pack(">H", len(nm)) + nm + content
    header = (
        b"GPVF"
        + bytes([1])
        + repo
        + file_id
        + struct.pack(">I", version)
        + struct.pack(">Q", created_at)
        + struct.pack(">I", len(plain))
        + salt
        + nonce
    )
    assert len(header) == 97
    key = hkdf_sha256(
        salt, master, DOMAIN_FILE_KEY + repo + file_id + struct.pack(">I", version), 32
    )
    return key, header + aead_seal(key, nonce, DOMAIN_FILE_AAD + header, plain)


def earlier_wrap_master(kek, master, salt, nonce):
    header = b"GPVK" + bytes([1]) + salt + nonce
    assert len(header) == 49
    key = hkdf_sha256(salt, kek, EARLIER_DOMAIN_MASTER_KEY, 32)
    return key, header + aead_seal(key, nonce, EARLIER_DOMAIN_MASTER_AAD + header, master)


def wrap_master(blob, enclave_public, ephemeral_public, shared, master, nonce):
    header = (
        b"GPVK"
        + bytes([2])
        + struct.pack(">H", len(blob))
        + blob
        + enclave_public
        + ephemeral_public
        + nonce
    )
    salt = hashlib.sha256(DOMAIN_MASTER_SALT + enclave_public + ephemeral_public).digest()
    key = hkdf_sha256(salt, shared, DOMAIN_MASTER_KEY, 32)
    return salt, key, header + aead_seal(key, nonce, DOMAIN_MASTER_AAD + header, master)


def main():
    self_check()
    master = bytes(range(0x00, 0x20))
    kek = bytes(range(0x40, 0x60))
    anchor = "/Users/example/Code/project"
    repo = repo_id(anchor)
    file_id = bytes(range(0x10, 0x20))
    out = {
        "note": "Generated by gen_vectors.py, an independent RFC 8439 / RFC 5869 implementation; compared byte for byte by src/vault/kat_tests.rs.",
        "master": master.hex(),
        "kek": kek.hex(),
        "anchor": anchor,
        "repo_id": repo.hex(),
        "file_id": file_id.hex(),
    }
    cases = []
    for label, version, created_at, kind, name, content, salt_byte, nonce_byte in [
        ("dotenv", 1, 1_700_000_000, 1, ".env", b"API_KEY=op://Private/api/key\nDEBUG=1\n", 0xA0, 0xB0),
        ("file", 7, 1_800_000_123, 2, "service-account.json", b"\x00\x01\x02 raw bytes \xff", 0xC0, 0xD0),
        ("empty", 2, 0, 2, "empty.bin", b"", 0xE0, 0xF0),
    ]:
        salt = bytes([salt_byte]) * 32
        nonce = bytes([nonce_byte]) * 12
        key, blob = seal_file(master, repo, file_id, version, created_at, kind, name, content, salt, nonce)
        cases.append(
            {
                "label": label,
                "version": version,
                "created_at": created_at,
                "kind": kind,
                "name": name,
                "content_hex": content.hex(),
                "salt": salt.hex(),
                "nonce": nonce.hex(),
                "file_key": key.hex(),
                "file": blob.hex(),
            }
        )
    out["files"] = cases
    wsalt = bytes([0x11]) * 32
    wnonce = bytes([0x22]) * 12
    _, wblob = earlier_wrap_master(kek, master, wsalt, wnonce)
    out["earlier_master_wrap"] = {"file": wblob.hex()}
    # Not real points: the vectors pin the derivation and the layout, which treat
    # the public keys as bytes (the leading 0x04 is the only thing parsed).
    shared = bytes(range(0x60, 0x80))
    blob = bytes((i * 7 + 3) & 0xFF for i in range(61))
    enclave_public = b"\x04" + bytes(range(0x80, 0xC0))
    ephemeral_public = b"\x04" + bytes(range(0xC0, 0x100))
    vnonce = bytes([0x33]) * 12
    salt2, key2, file2 = wrap_master(blob, enclave_public, ephemeral_public, shared, master, vnonce)
    out["master_wrap"] = {
        "shared": shared.hex(),
        "enclave_blob": blob.hex(),
        "enclave_public": enclave_public.hex(),
        "ephemeral_public": ephemeral_public.hex(),
        "nonce": vnonce.hex(),
        "salt": salt2.hex(),
        "wrap_key": key2.hex(),
        "file": file2.hex(),
    }
    print(json.dumps(out, indent=2))


if __name__ == "__main__":
    main()
