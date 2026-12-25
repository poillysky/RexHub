#!/usr/bin/env python3
"""Offline deterministic local test vector generator for rexhub-p115.

Run from repository root (never touches network):
    server/api/.venv/bin/python server/rust/crates/rexhub-p115/tests/gen_local_vectors.py
"""
import base64
import json
import os
import random
import sys
from pathlib import Path
from urllib.parse import urlencode

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[4] / "api/.venv/lib/python3.12/site-packages"))

import p115cipher as c  # noqa: E402
import p115pickcode as pc  # noqa: E402
from Crypto.PublicKey import ECC  # noqa: E402
from p115cipher import util  # noqa: E402

P = (1 << 224) - (1 << 96) + 1
B = int("b4050a850c04b3abf54132565044b0b7d7bfd8ba270b39432355ffb4", 16)
A = -3
GX = int("b70e0cbd6bb4bf7f321390b94a03c1d356c21122343280d6115c1d21", 16)
GY = int("bd376388b5f723fb4c22dfe6cd4375a05a07476444d5819985007e34", 16)
ORDER = int("ffffffffffffffffffffffffffff16a2e0b8f03e13dd29455c5c2a3d", 16)


def ec_add(p1, p2):
    if p1 is None:
        return p2
    if p2 is None:
        return p1
    x1, y1 = p1
    x2, y2 = p2
    if x1 == x2:
        if (y1 + y2) % P == 0:
            return None
        m = ((3 * x1 * x1 + A) * pow(2 * y1, -1, P)) % P
    else:
        m = ((y2 - y1) * pow((x2 - x1) % P, -1, P)) % P
    x3 = (m * m - x1 - x2) % P
    y3 = (m * (x1 - x3) - y1) % P
    return (x3, y3)


def ec_mul(k, pt):
    res = None
    add = pt
    while k:
        if k & 1:
            res = ec_add(res, add)
        add = ec_add(add, add)
        k >>= 1
    return res


def scalar_mul_bytes(d, point_bytes):
    pt = (int.from_bytes(point_bytes[:28], "big"), int.from_bytes(point_bytes[28:], "big"))
    res = ec_mul(d, pt)
    return res[0].to_bytes(28, "big")


def check_refs():
    assert (GY * GY - (GX * GX * GX + A * GX + B)) % P == 0
    for d in (1, 2, 123456789):
        k = ECC.construct(curve="P-224", d=d)
        pt = ec_mul(d, (GX, GY))
        assert int(k.pointQ.x) == pt[0] and int(k.pointQ.y) == pt[1]
        assert ec_mul(ORDER, (GX, GY)) is None


def expect_err(fn):
    try:
        return False, fn()
    except Exception:
        return True, None


def gen_pickcode(rng):
    cases = []

    def add(op, args, fn):
        err, val = expect_err(fn)
        row = {"op": op, "args": args, "expect_err": err}
        if not err:
            if isinstance(val, bool):
                row["expect"] = val
            elif isinstance(val, int):
                row["expect"] = str(val)
            else:
                row["expect"] = val
        cases.append(row)

    ids = [
        0, 1, 2, 35, 36, 37, 1295, 1296, 12345678901234567890,
        2**64, 2**100 + 123456789, -1, -42,
    ]
    sps = ["0000", "", "12", "0abc", "0z9z", "fa12abcd", "fb1234", "a1b2c3d4",
           "01ab", "e1234xyz", "f", "123456", "0"]
    prefixes = ["", "a", "b", "c", "d", "e", "fa", "fb", "fc", "fd", "fe"]
    combos = list(zip(ids[:6], sps[:6]))
    for _ in range(80):
        combos.append((rng.choice(ids), rng.choice(sps)))
    for i, (id_val, sp) in enumerate(combos):
        pf = prefixes[i % len(prefixes)]
        use_w = bool(i % 2)
        args = {"id": str(id_val), "stable_point": sp, "prefix": pf}
        if use_w:
            add("to_pickcode_from_int", args, lambda i=id_val, s=sp, p=pf: pc.to_pickcode(i, s, prefix=p))
        else:
            add("id_to_pickcode", args, lambda i=id_val, s=sp, p=pf: pc.id_to_pickcode(i, s, prefix=p))

    for bad_prefix in ("g", "zz", "fa1"):
        add("id_to_pickcode", {"id": "123", "stable_point": "0000", "prefix": bad_prefix},
            lambda p=bad_prefix: pc.id_to_pickcode(123, "0000", prefix=p))
        add("id_to_pickcode", {"id": "0", "stable_point": "0000", "prefix": bad_prefix},
            lambda p=bad_prefix: pc.id_to_pickcode(0, "0000", prefix=p))

    strings = [
        "", "0", "12345", "-123", " 42 ", "+7", "1_000", "- 1", "abc", "a1234", "b5", "f",
        "fa", "fa123", "fa12345", "invalid!!", "0z9z", "a4hhhh", "b34vly6m5x4", "fahsabcd",
        "z12345", "gggggg", "ab", "中文abc", "a1234567z", "00000", "0123", "-0",
    ]
    for s in strings:
        add("pickcode_to_id", {"value": s}, lambda s=s: pc.pickcode_to_id(s))
        add("to_id", {"value": s}, lambda s=s: pc.to_id(s))
        add("get_stable_point", {"value": s}, lambda s=s: pc.get_stable_point(s))
        add("is_valid_pickcode", {"value": s}, lambda s=s: pc.is_valid_pickcode(s))
        add("to_pickcode_str", {"value": s, "stable_point": "0abc", "prefix": "b"},
            lambda s=s: pc.to_pickcode(s, "0abc", prefix="b"))
    for sp in ("m5x4", "a123", "zzzz", "000m"):
        add("get_stable_point", {"value": "12" + sp}, lambda sp=sp: pc.get_stable_point("12" + sp))
        add("is_valid_pickcode", {"value": "b1234" + sp}, lambda sp=sp: pc.is_valid_pickcode("b1234" + sp))

    for n in (-1, 0, 35, 36, -36, 10**50 + 7, -10**40 - 3):
        add("b36encode", {"value": str(n)}, lambda n=n: pc.b36encode(n))
    for s in ("zzzzzzzzzz", "-1z", " 1_0 ", "10__1", "_10", "", "+1Z"):
        add("b36decode", {"value": s}, lambda s=s: pc.b36decode(s))
    return cases


def gen_aes(rng):
    out = []
    lengths = [0, 1, 15, 16, 17, 31, 32, 33, 47, 48, 49, 64, 100]
    lengths += [rng.randrange(0, 140) for _ in range(16)]
    for i, n in enumerate(lengths):
        klen = (16, 24, 32)[i % 3]
        key = bytes(rng.randrange(256) for _ in range(klen))
        iv = bytes(rng.randrange(256) for _ in range(16))
        if i == 3:
            plain = b"A" * 15 + b"\x01"
        elif i == 4:
            plain = b"B" * 31 + b"\x01"
        else:
            plain = bytes(rng.randrange(256) for _ in range(n))
        ct = util.aes_cbc_encrypt(plain, key, iv)
        derr, dec = expect_err(lambda: util.aes_cbc_decrypt(ct, key, iv))
        row = {
            "input": {"key_hex": key.hex(), "iv_hex": iv.hex(), "plaintext_hex": plain.hex()},
            "expected_cipher_hex": ct.hex(),
            "expected_decrypt_hex": None if derr else dec.hex(),
            "decrypt_error": derr,
        }
        out.append(row)
    # Bad key / IV lengths and non-block-aligned ciphertext truncation.
    key, iv = b"0" * 16, b"1" * 16
    bad_key = util.aes_cbc_encrypt(b"abc", key, iv)
    out.append({
        "input": {"key_hex": "00" * 15, "iv_hex": iv.hex(), "plaintext_hex": "616263"},
        "expected_cipher_hex": None, "expected_error": True,
        "expected_decrypt_hex": None, "decrypt_error": True,
    })
    trunc = bad_key + b"\xff\x01\x02"
    out.append({
        "input": {"key_hex": key.hex(), "iv_hex": iv.hex(), "plaintext_hex": "616263"},
        "expected_cipher_hex": bad_key.hex(), "expected_error": False,
        "expected_decrypt_hex": util.aes_cbc_decrypt(trunc, key, iv).hex(),
        "decrypt_error": False, "decrypt_input_hex": trunc.hex(),
    })
    return out


def gen_rsa(rng):
    out = []
    lengths = [0, 1, 2, 15, 16, 50, 100, 101, 116, 117, 118, 150, 233, 234, 300, 0, 17, 64, 120, 235, 260, 333, 444, 500]
    for i, n in enumerate(lengths):
        mode = "default" if i % 3 == 0 else "explicit"
        rk = None if mode == "default" else bytes(rng.randrange(256) for _ in range(16))
        msg = bytes(rng.randrange(256) for _ in range(n))
        enc = c.rsa_encrypt(msg) if mode == "default" else c.rsa_encrypt(msg, rand_key=rk)
        derr, dec = expect_err(lambda: c.rsa_decrypt(enc) if mode == "default" else c.rsa_decrypt(enc, rand_key=rk))
        out.append({
            "plaintext_hex": msg.hex(),
            "rand_key_mode": mode,
            "rand_key_hex": None if rk is None else rk.hex(),
            "expected_encrypt_b64": enc.decode("ascii"),
            "expected_encrypt_bytes_hex": enc.hex(),
            "expected_decrypt_hex": None if derr else dec.hex(),
            "decrypt_error": derr,
        })
    return out


def gen_rsa_gen_key(rng):
    out = []
    for sk_len, rk_len in [(4, 16), (12, 16), (4, 4), (12, 12), (1, 1), (8, 8), (16, 16), (16, 32), (0, 0), (0, 16), (5, 3), (20, 40)]:
        rk = bytes(rng.randrange(256) for _ in range(rk_len))
        err, val = expect_err(lambda: util.rsa_gen_key(rk, sk_len))
        out.append({
            "rand_key_hex": rk.hex(), "sk_len": sk_len,
            "expect_err": err, "expected_key_hex": None if err else bytes(val).hex(),
        })
    return out


def gen_ecdh_token(rng):
    out = []
    pubkeys = [None, bytes(range(1, 31)), bytes(rng.randrange(1, 256) for _ in range(30))]
    timestamps = [0, 1, 255, 65536, 1700000000, 4294967295]
    for ts in timestamps:
        for pk in pubkeys:
            tok = c.ecdh_encode_token(ts) if pk is None else c.ecdh_encode_token(ts, pubkey=pk)
            derr, dec = expect_err(lambda t=tok: c.ecdh_decode_token(t))
            out.append({
                "timestamp": ts, "pubkey_hex": None if pk is None else pk.hex(),
                "expect_err": False, "expected_token_b64": tok.decode("ascii"),
                "expected_decoded_timestamp": None if derr else dec[0],
                "expected_decoded_pubkey_hex": None if derr else dec[1].hex(),
                "decode_error": derr,
            })
    for ts in (-1, 2**32):
        err, _ = expect_err(lambda ts=ts: c.ecdh_encode_token(ts))
        out.append({"timestamp": ts, "pubkey_hex": None, "expect_err": True, "expected_token_b64": None})
    for pk in (b"short", bytes(range(25))):
        tok = c.ecdh_encode_token(12345, pubkey=pk)
        err, dec = expect_err(lambda t=tok: c.ecdh_decode_token(t))
        out.append({
            "timestamp": 12345, "pubkey_hex": pk.hex(), "expect_err": False,
            "expected_token_b64": tok.decode("ascii"),
            "expected_decoded_timestamp": None if err else dec[0],
            "expected_decoded_pubkey_hex": None if err else dec[1].hex(),
            "decode_error": err,
        })
    return out


def gen_ecdh_keypair(rng):
    out = []
    privs = [1, 2, 3, ORDER - 1, (1 << 224) - 2**96]
    privs = [d % ORDER for d in privs if 1 <= (d % ORDER) < ORDER]
    while len(privs) < 12:
        d = rng.randrange(1, ORDER)
        privs.append(d)
    for d in privs:
        priv_bytes = d.to_bytes(28, "big")
        pub_point = ec_mul(d, (GX, GY))
        x, y = pub_point
        pub30 = bytes([0x1D, 0x02 + (y & 1)]) + x.to_bytes(28, "big")
        shared = scalar_mul_bytes(d, util.ECDH_REMOTE_PUBKEY)
        assert shared == scalar_mul_bytes(d, util.ECDH_REMOTE_PUBKEY)
        # Cross-check local public key x,y with pycryptodome.
        k = ECC.construct(curve="P-224", d=d)
        assert int(k.pointQ.x) == x and int(k.pointQ.y) == y
        out.append({
            "private_key_hex": priv_bytes.hex(),
            "expected_pubkey_hex": pub30.hex(),
            "expected_shared_secret_hex": shared.hex(),
            "expected_key16_hex": shared[:16].hex(),
            "expected_iv16_hex": shared[-16:].hex(),
        })
    return out


def gen_urlencode(rng):
    specials = [
        "中文文件名.zip", "hello world", "a+b=c&d", "100%", "a/b/c", "~tilde", "!bang*star()",
        "emoji🎉test", "quote\"and'apos", "line\nbreak\ttab", "a?b#c@d;e:f", "全角：，。【】",
        " leading and trailing ", "\x00null", "0", "", "ümlaut_éà", "φφφ",
    ]
    cases = []
    for i in range(25):
        pairs = []
        for j in range(rng.randrange(1, 6)):
            k = f"k{rng.randrange(4)}" if i % 3 == 0 else rng.choice(specials)
            v = specials[(i + j) % len(specials)]
            pairs.append([k, v])
        encoded = urlencode(sorted((k, v) for k, v in pairs))
        cases.append({"pairs": pairs, "expected": encoded, "expected_hex": encoded.encode("latin-1").hex()})
    return cases


def gen_upload_payload():
    bases = [
        {
            "userkey": "abcdef0123456789", "userid": "0012345", "fileid": "A" * 40,
            "filesize": "0", "target": "U12345-0", "sign_key": "sk", "sign_val": "sv",
            "appversion": "36.2.28", "filename": "中文 文件+100%/~!*().zip",
            "path": "目录/子 目录", "empty": "", "zero_str": "0",
        },
        {
            "userkey": "0123456789abcdef", "userid": "80000001", "fileid": "b" * 40,
            "filesize": "1048576", "target": "U_1_12345", "sign_key": "", "sign_val": "",
            "appversion": "3.0.0", "top_bd": "1", "appid_str": "0",
        },
    ]
    for i in range(6):
        rng = random.Random(9000 + i)
        bases.append({
            "userkey": "".join(rng.choice("0123456789abcdef") for _ in range(32)),
            "userid": str(rng.randrange(100000, 99999999)),
            "fileid": "".join(rng.choice("0123456789ABCDEF") for _ in range(40)),
            "filesize": str(rng.randrange(0, 10**12)),
            "target": f"U_{rng.randrange(1, 120)}_{rng.randrange(0, 99999)}",
            "sign_key": rng.choice(["", "key+1", "二次验证"]),  # non-ASCII sign_key -> ascii error case
            "sign_val": "ABC123",
            "appversion": rng.choice(["36.2.28", "3.0.0", "37"]),
            "extra": rng.choice(["中文值 ~!*()", "a b+c/d%e", ""]),
        })
    bad_nonascii = dict(bases[0], sign_key="非ascii")
    bad_missing = dict(bases[0])
    del bad_missing["appversion"]
    bases.extend([bad_nonascii, bad_missing])
    times = [1700000000, 1700000001, 1735689600, 1800000000, 0, 1, 2147483647, 4294967295, 1700000999, 1700001000]
    out = []
    for i, pld in enumerate(bases):
        work = dict(pld)
        orig = c.time
        t = times[i % len(times)]
        c.time = lambda t=t: t
        try:
            err, res = expect_err(lambda: c.make_upload_payload(work))
        finally:
            c.time = orig
        row = {
            "payload": pld, "timestamp": t, "expect_err": err,
            "expected_params": None if err else res["params"],
            "expected_data_hex": None if err else res["data"].hex(),
            "expected_mutated_payload_str": None if err else {k: str(v) for k, v in work.items()},
            "expected_form_plaintext": None if err else util.aes_cbc_decrypt(res["data"], c.AES_KEY, c.AES_IV).decode("ascii"),
        }
        out.append(row)
    return out


def gen_lz4():
    import ctypes

    cases = []
    lib = util._lz4
    lib.LZ4_compressBound.argtypes = [ctypes.c_int]
    lib.LZ4_compressBound.restype = ctypes.c_int
    lib.LZ4_compress_default.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int, ctypes.c_int]
    lib.LZ4_compress_default.restype = ctypes.c_int

    def real_block(raw):
        cap = lib.LZ4_compressBound(len(raw))
        dst = ctypes.create_string_buffer(cap)
        n = lib.LZ4_compress_default(raw, dst, len(raw), cap)
        assert n > 0, "LZ4_compress_default failed"
        return dst.raw[:n]

    def wrap(blocks):
        out = bytearray()
        for blk in blocks:
            out += len(blk).to_bytes(2, "little") + blk
        return bytes(out)

    lit = lambda raw: (bytes([min(len(raw), 15) << 4]) + (bytes([len(raw) - 15]) if len(raw) >= 15 else b"") + raw)
    raw_samples = [
        b"hello 115 lz4",
        b"A" * 10000,  # offset=1 runs with extended match lengths (multi-block)
        (b"abc12345" * 1500) + bytes(i % 251 for i in range(3000)),  # short-offset matches
        "中文压缩测试".encode() * 1000,
        bytes((i * 7) % 256 for i in range(8192)),  # exact 0x2000 uncompressed size
        b"q" * 9000 + bytes(range(256)) * 20,
    ]
    for raw in raw_samples:
        blocks = []
        for i in range(0, len(raw), 0x2000):
            blocks.append(real_block(raw[i:i + 0x2000]))
        cont = wrap(blocks)
        expected = util.lz4_decompress(cont)
        assert expected == raw
        cases.append({"container_hex": cont.hex(), "expected_hex": expected.hex(), "expect_err": False})
    mixed_cont = wrap([lit(b"lead"), real_block(b"m" * 200), lit(b"tail")])
    cases.append({"container_hex": mixed_cont.hex(), "expected_hex": util.lz4_decompress(mixed_cont).hex(), "expect_err": False})

    blk = lit(b"abc")
    c1 = len(blk).to_bytes(2, "little") + blk
    extra_cases = [
        c1 + b"\x01",                 # <=2 trailing bytes ignored -> b"abc"
        c1 + b"\x01\x00",             # 2-byte prefix is not parsed because len==2
        c1 + b"\x00\x00\xff\xff",     # zero block length breaks -> b"abc"
        c1 + b"\x01\x00\x00\x00",     # len>2 and nonzero len=1 block? parsed as block b"\x00" -> Python behavior
        (b"\x04\x00" + b"\x10A\x00\x00"),  # offset 0
        (b"\x05\x00" + b"\x01A\x05\x00\x00"),  # invalid offset distance
        (b"\x02\x00" + b"\xf0\x00"),  # truncated literal length extension
    ]
    for cont in extra_cases:
        err, val = expect_err(lambda cont=cont: bytes(util.lz4_decompress(cont)))
        # Note: liblz4 (ctypes) rejects some malformed blocks that the pure-Python
        # decoder tolerates; our Rust decoder bounds-checks safely and must not panic.
        cases.append({"container_hex": cont.hex(), "expected_hex": None if err else val.hex(), "expect_err": err})
    return cases


def gen_xor(rng):
    out = []
    for kl in (1, 2, 3, 4, 5, 11, 12, 16):
        for n in (0, 1, 2, 3, 4, 5, 6, 13, 24, 31):
            src = bytes(rng.randrange(256) for _ in range(n))
            key = bytes(rng.randrange(256) for _ in range(kl))
            out.append({"src_hex": src.hex(), "key_hex": key.hex(), "expected_hex": bytes(util.xor(src, key)).hex()})
    return out


def main():
    check_refs()
    rng = random.Random(20261224)
    data = {
        "xor": gen_xor(rng),
        "pickcode": gen_pickcode(rng),
        "aes_cbc": gen_aes(rng),
        "rsa": gen_rsa(rng),
        "rsa_gen_key": gen_rsa_gen_key(rng),
        "ecdh_token": gen_ecdh_token(rng),
        "ecdh_keypair": gen_ecdh_keypair(rng),
        "urlencode": gen_urlencode(rng),
        "upload_payload": gen_upload_payload(),
        "lz4": gen_lz4(),
    }
    out_path = HERE / "local_vectors.json"
    out_path.write_text(json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True) + "\n")
    print({k: len(v) for k, v in data.items()}, "total:", sum(len(v) for v in data.values()))


if __name__ == "__main__":
    main()
