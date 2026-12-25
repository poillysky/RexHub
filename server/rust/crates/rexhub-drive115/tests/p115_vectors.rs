use std::collections::BTreeMap;
use std::path::PathBuf;

use hex::FromHex;
use num_bigint::BigInt;
use rexhub_drive115::constants::*;
use rexhub_drive115::crypto::*;
use rexhub_drive115::pickcode::*;
use serde_json::Value;

fn from_hex(s: &str) -> Vec<u8> {
    Vec::from_hex(s).expect("valid hex in vector")
}

fn local_vectors() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/local_vectors.json");
    let text = std::fs::read_to_string(p).expect("local_vectors.json exists");
    serde_json::from_str(&text).expect("valid local_vectors.json")
}

fn load_contract() -> Option<Value> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contract/p115_vectors.json");
    let text = std::fs::read_to_string(&p).expect("contract/p115_vectors.json must exist");
    Some(serde_json::from_str(&text).expect("valid p115_vectors.json"))
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing string field {key} in {v}"))
}

fn norm_scalar(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        s.to_owned()
    } else if let Some(b) = v.as_bool() {
        b.to_string()
    } else {
        v.to_string()
    }
}

fn big_from_json(v: &Value) -> BigInt {
    if let Some(s) = v.as_str() {
        return s.parse::<BigInt>().expect("decimal BigInt");
    }
    if let Some(n) = v.as_i64() {
        return BigInt::from(n);
    }
    if let Some(n) = v.as_u64() {
        return BigInt::from(n);
    }
    panic!("expected integer JSON value, got {v}");
}

#[test]
fn contract_constants_match() {
    let Some(doc) = load_contract() else { return };
    let c = &doc["constants"];
    assert_eq!(hex::encode(AES_KEY), str_field(c, "default_aes_key_hex"));
    assert_eq!(hex::encode(AES_IV), str_field(c, "default_aes_iv_hex"));
    assert_eq!(
        hex::encode(AES_PUBKEY),
        str_field(c, "default_aes_pubkey_hex")
    );
    assert_eq!(hex::encode(RSA_KEY), str_field(c, "rsa_default_key_hex"));
    assert_eq!(AES_KEY.len(), 16);
    assert_eq!(AES_IV.len(), 16);
    assert_eq!(AES_PUBKEY.len(), 30);
    assert_eq!(&CRC_SALT, b"^j>WD3Kr?J2gLFjD4W2y@");
    assert_eq!(&MD5_SALT, b"Qclm8MGWUv59TnrR0XPg");
    assert_eq!(G_KEY_L.len(), 12);
    assert_eq!(G_KEY_S.len(), 4);
    assert_eq!(G_KTS.len(), 144);
    assert_eq!(ECDH_REMOTE_PUBKEY.len(), 56);
    assert_eq!(RSA_PUBKEY_N_BYTES.len(), 128);
    parse_remote_public_key(&ECDH_REMOTE_PUBKEY).expect("remote pubkey on P-224");
}

#[test]
fn contract_pickcode_all_pass() {
    let Some(doc) = load_contract() else { return };
    let mut count = 0usize;
    for row in doc["pickcode"].as_array().unwrap() {
        let input = &row["input"];
        let id = big_from_json(&input["id"]);
        let sp = str_field(input, "stable_point");
        let prefix = str_field(input, "prefix");
        let use_wrapper = input["use_to_pickcode_wrapper"].as_bool().unwrap();
        let got = if use_wrapper {
            to_pickcode_from_int(id, sp, prefix)
        } else {
            id_to_pickcode(id, sp, prefix)
        };
        assert_eq!(got.unwrap(), str_field(row, "expected"), "row {row}");

        let enc = str_field(row, "expected");
        let dec = pickcode_to_id(enc).unwrap();
        assert_eq!(dec, big_from_json(&row["expected_pickcode_to_id"]));

        if row["is_valid_pickcode_error"].is_null() {
            assert_eq!(
                is_valid_pickcode(enc).unwrap(),
                row["expected_is_valid_pickcode"].as_bool().unwrap(),
                "is_valid row {row}"
            );
        } else {
            assert!(
                is_valid_pickcode(enc).is_err(),
                "expected is_valid err: {row}"
            );
        }

        if row["get_stable_point_error"].is_null() {
            assert_eq!(
                get_stable_point(enc).unwrap(),
                str_field(row, "expected_get_stable_point")
            );
        } else {
            assert!(
                get_stable_point(enc).is_err(),
                "expected stable point err: {row}"
            );
        }
        count += 1;
    }
    for row in doc["pickcode_to_id"].as_array().unwrap() {
        let val = str_field(&row["input"], "value");
        let got = to_id(val);
        if row["error"].is_null() {
            assert_eq!(got.unwrap(), big_from_json(&row["expected"]));
        } else {
            assert!(got.is_err(), "expected to_id error for {val}");
        }
        count += 1;
    }
    assert_eq!(count, 89);
    eprintln!("contract pickcode cases passed: {count}");
}

#[test]
fn contract_aes_and_ecdh_all_pass() {
    let Some(doc) = load_contract() else { return };
    let mut count = 0usize;

    for row in doc["aes_cbc"].as_array().unwrap() {
        let input = &row["input"];
        let key = from_hex(str_field(input, "key_hex"));
        let iv = from_hex(str_field(input, "iv_hex"));
        let pt = from_hex(str_field(input, "plaintext_hex"));
        let ct = aes_cbc_encrypt(&pt, &key, &iv).unwrap();
        assert_eq!(ct, from_hex(str_field(row, "expected_cipher_hex")));
        let dec = aes_cbc_decrypt(&ct, &key, &iv);
        if row["decrypt_error"].is_null() {
            assert_eq!(
                dec.unwrap(),
                from_hex(str_field(row, "expected_decrypt_hex"))
            );
        } else {
            assert!(dec.is_err(), "expected decrypt error: {row}");
        }
        count += 1;
    }

    for row in doc["rsa_gen_key"].as_array().unwrap() {
        let input = &row["input"];
        let rk = from_hex(str_field(input, "rand_key_hex"));
        let sk_len = input["sk_len"].as_u64().unwrap() as usize;
        assert_eq!(
            rsa_gen_key(&rk, sk_len).unwrap(),
            from_hex(str_field(row, "expected_key_hex"))
        );
        count += 1;
    }

    for row in doc["rsa"].as_array().unwrap() {
        let input = &row["input"];
        let pt = from_hex(str_field(input, "plaintext_hex"));
        let mode = str_field(input, "rand_key_mode");
        let (enc, dec) = if mode == "default" {
            assert_eq!(hex::encode(RSA_KEY), str_field(row, "branch_key_hex"));
            let e = rsa_encrypt(&pt).unwrap();
            let d = rsa_decrypt(&e);
            (e, d)
        } else {
            let rk = from_hex(str_field(input, "rand_key_hex"));
            let branch = rsa_gen_key(&rk, 4).unwrap();
            assert_eq!(hex::encode(branch), str_field(row, "branch_key_hex"));
            let e = rsa_encrypt_with_rand_key(&pt, &rk).unwrap();
            let d = rsa_decrypt_with_rand_key(&e, &rk);
            (e, d)
        };
        assert_eq!(
            hex::encode(&enc),
            str_field(row, "expected_encrypt_bytes_hex")
        );
        assert_eq!(
            std::str::from_utf8(&enc).unwrap(),
            str_field(row, "expected_encrypt_b64")
        );
        if row["decrypt_error"].is_null() {
            assert_eq!(
                dec.unwrap(),
                from_hex(str_field(row, "expected_decrypt_hex"))
            );
        } else {
            assert!(dec.is_err(), "expected rsa_decrypt error: {row}");
        }
        count += 1;
    }

    for row in doc["ecdh_aes_encrypt"].as_array().unwrap() {
        let input = &row["input"];
        let key = from_hex(str_field(input, "aes_key_hex"));
        let iv = from_hex(str_field(input, "aes_iv_hex"));
        let pt = from_hex(str_field(input, "plaintext_hex"));
        let ct = if input["use_default_key_iv"].as_bool().unwrap() {
            ecdh_aes_encrypt(&pt).unwrap()
        } else {
            ecdh_aes_encrypt_with_key_iv(&pt, &key, &iv).unwrap()
        };
        assert_eq!(ct, from_hex(str_field(row, "expected_cipher_hex")));
        let aes_only = aes_cbc_decrypt(&ct, &key, &iv);
        if let Some(h) = row["expected_aes_cbc_only_decrypt_hex"].as_str() {
            assert_eq!(aes_only.unwrap(), from_hex(h));
        } else {
            assert!(aes_only.is_err());
        }
        let dec = ecdh_aes_decrypt_with_key_iv(&ct, &key, &iv);
        if row["ecdh_aes_decrypt_error"].is_null() {
            assert_eq!(
                dec.unwrap(),
                from_hex(str_field(row, "expected_ecdh_aes_decrypt_hex"))
            );
        } else {
            assert!(dec.is_err(), "expected ecdh_aes_decrypt error: {row}");
        }
        count += 1;
    }

    for row in doc["ecdh_aes_lz4_roundtrip"].as_array().unwrap() {
        let input = &row["input"];
        let container = from_hex(str_field(input, "lz4_container_hex"));
        let raw = lz4_decompress(&container).unwrap();
        assert_eq!(raw, from_hex(str_field(input, "original_plaintext_hex")));
        let key = from_hex(str_field(input, "aes_key_hex"));
        let iv = from_hex(str_field(input, "aes_iv_hex"));
        let ct = ecdh_aes_encrypt_with_key_iv(&container, &key, &iv).unwrap();
        assert_eq!(ct, from_hex(str_field(row, "expected_cipher_hex")));
        let dec = ecdh_aes_decrypt_with_key_iv(&ct, &key, &iv).unwrap();
        assert_eq!(
            hex::encode(dec),
            str_field(row, "expected_decrypted_plaintext_hex")
        );
        count += 1;
    }

    for row in doc["ecdh_token"].as_array().unwrap() {
        let input = &row["input"];
        let ts = input["timestamp"].as_u64().unwrap() as u32;
        let pk = input["pubkey_hex"].as_str().map(from_hex);
        let tok = ecdh_encode_token(ts, pk.as_deref()).unwrap();
        assert_eq!(tok, str_field(row, "expected_token_b64"));
        assert_eq!(
            hex::encode(tok.as_bytes()),
            str_field(row, "expected_token_hex")
        );
        let (dts, dpk) = ecdh_decode_token(&tok).unwrap();
        assert_eq!(
            dts,
            row["expected_decoded_timestamp"].as_u64().unwrap() as u32
        );
        assert_eq!(
            hex::encode(dpk),
            str_field(row, "expected_decoded_pubkey_hex")
        );
        count += 1;
    }

    for row in doc["upload_payload"].as_array().unwrap() {
        let input = &row["input"];
        let payload: BTreeMap<String, String> =
            serde_json::from_value(input["payload"].clone()).unwrap();
        let ts = input["fixed_time"].as_i64().unwrap();
        let res = make_upload_payload_at(&payload, ts).unwrap();
        assert_eq!(
            res.params.k_ec,
            str_field(&row["expected_params"], "k_ec"),
            "upload row {row}"
        );
        assert_eq!(hex::encode(&res.data), str_field(row, "expected_data_hex"));
        assert_eq!(
            res.form_plaintext,
            str_field(row, "expected_form_plaintext")
        );
        let expected_mut: BTreeMap<String, String> = row["expected_mutated_payload"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), norm_scalar(v)))
            .collect();
        assert_eq!(res.mutated_payload, expected_mut);
        count += 1;
    }
    assert_eq!(count, 93);
    eprintln!("contract crypto/aes/rsa/ecdh/upload cases passed: {count}");
}

#[test]
fn local_pickcode_vectors_all_pass() {
    let doc = local_vectors();
    let rows = doc["pickcode"].as_array().unwrap();
    for row in rows {
        let op = str_field(row, "op");
        let a = &row["args"];
        let got: Result<String, PickcodeError> = match op {
            "id_to_pickcode" => {
                let id = str_field(a, "id").parse::<BigInt>().unwrap();
                id_to_pickcode(id, str_field(a, "stable_point"), str_field(a, "prefix"))
            }
            "to_pickcode_from_int" => {
                let id = str_field(a, "id").parse::<BigInt>().unwrap();
                to_pickcode_from_int(id, str_field(a, "stable_point"), str_field(a, "prefix"))
            }
            "to_pickcode_str" => to_pickcode(
                str_field(a, "value"),
                str_field(a, "stable_point"),
                str_field(a, "prefix"),
            ),
            "pickcode_to_id" => pickcode_to_id(str_field(a, "value")).map(|n| n.to_string()),
            "to_id" => to_id(str_field(a, "value")).map(|n| n.to_string()),
            "get_stable_point" => get_stable_point(str_field(a, "value")),
            "is_valid_pickcode" => is_valid_pickcode(str_field(a, "value")).map(|b| b.to_string()),
            "b36encode" => {
                let n = str_field(a, "value").parse::<BigInt>().unwrap();
                Ok(b36encode(n))
            }
            "b36decode" => b36decode(str_field(a, "value")).map(|n| n.to_string()),
            other => panic!("unknown local pickcode op {other}"),
        };
        if row["expect_err"].as_bool().unwrap() {
            assert!(got.is_err(), "expected error for {row}, got {got:?}");
        } else {
            assert_eq!(got.unwrap(), norm_scalar(&row["expect"]), "row {row}");
        }
    }
    eprintln!("local pickcode cases passed: {}", rows.len());
}

#[test]
fn local_aes_rsa_vectors_all_pass() {
    let doc = local_vectors();
    let mut count = 0usize;
    for row in doc["xor"].as_array().unwrap() {
        let src = from_hex(str_field(row, "src_hex"));
        let key = from_hex(str_field(row, "key_hex"));
        assert_eq!(
            xor_bytes(&src, &key).unwrap(),
            from_hex(str_field(row, "expected_hex"))
        );
        count += 1;
    }
    for row in doc["aes_cbc"].as_array().unwrap() {
        let input = &row["input"];
        let key = from_hex(str_field(input, "key_hex"));
        let iv = from_hex(str_field(input, "iv_hex"));
        let pt = from_hex(str_field(input, "plaintext_hex"));
        let expected_err = row["expected_error"].as_bool().unwrap_or(false);
        if expected_err {
            assert!(aes_cbc_encrypt(&pt, &key, &iv).is_err());
        } else {
            let ct = aes_cbc_encrypt(&pt, &key, &iv).unwrap();
            assert_eq!(ct, from_hex(str_field(row, "expected_cipher_hex")));
            let dec_in = row["decrypt_input_hex"]
                .as_str()
                .map(from_hex)
                .unwrap_or_else(|| ct.clone());
            let dec = aes_cbc_decrypt(&dec_in, &key, &iv);
            if row["decrypt_error"].as_bool().unwrap() {
                assert!(dec.is_err());
            } else {
                assert_eq!(
                    dec.unwrap(),
                    from_hex(str_field(row, "expected_decrypt_hex"))
                );
            }
        }
        count += 1;
    }

    for row in doc["rsa_gen_key"].as_array().unwrap() {
        let rk = from_hex(str_field(row, "rand_key_hex"));
        let sk_len = row["sk_len"].as_u64().unwrap() as usize;
        let got = rsa_gen_key(&rk, sk_len);
        if row["expect_err"].as_bool().unwrap() {
            assert!(got.is_err(), "expected rsa_gen_key err: {row}");
        } else {
            assert_eq!(got.unwrap(), from_hex(str_field(row, "expected_key_hex")));
        }
        count += 1;
    }

    for row in doc["rsa"].as_array().unwrap() {
        let pt = from_hex(str_field(row, "plaintext_hex"));
        let is_default = str_field(row, "rand_key_mode") == "default";
        let (enc, dec) = if is_default {
            let e = rsa_encrypt(&pt).unwrap();
            let d = rsa_decrypt(&e);
            (e, d)
        } else {
            let rk = from_hex(str_field(row, "rand_key_hex"));
            let e = rsa_encrypt_with_rand_key(&pt, &rk).unwrap();
            let d = rsa_decrypt_with_rand_key(&e, &rk);
            (e, d)
        };
        assert_eq!(
            hex::encode(&enc),
            str_field(row, "expected_encrypt_bytes_hex")
        );
        assert_eq!(
            std::str::from_utf8(&enc).unwrap(),
            str_field(row, "expected_encrypt_b64")
        );
        if row["decrypt_error"].as_bool().unwrap() {
            assert!(dec.is_err());
        } else {
            assert_eq!(
                dec.unwrap(),
                from_hex(str_field(row, "expected_decrypt_hex"))
            );
        }
        count += 1;
    }
    eprintln!("local AES/rsa_gen_key/rsa cases passed: {count}");
}

#[test]
fn local_ecdh_lz4_urlencode_upload_all_pass() {
    let doc = local_vectors();
    let mut count = 0usize;

    for row in doc["ecdh_token"].as_array().unwrap() {
        let ts = row["timestamp"].as_i64().unwrap();
        let pk = row["pubkey_hex"].as_str().map(from_hex);
        let enc = u32::try_from(ts)
            .map_err(|_| ())
            .and_then(|u| ecdh_encode_token(u, pk.as_deref()).map_err(|_| ()));
        if row["expect_err"].as_bool().unwrap() {
            assert!(enc.is_err());
            count += 1;
            continue;
        }
        let tok = enc.unwrap();
        assert_eq!(tok, str_field(row, "expected_token_b64"));
        let dec = ecdh_decode_token(&tok);
        if row["decode_error"].as_bool().unwrap() {
            assert!(dec.is_err());
        } else {
            let (dts, dpk) = dec.unwrap();
            assert_eq!(
                u64::from(dts),
                row["expected_decoded_timestamp"].as_u64().unwrap()
            );
            assert_eq!(
                hex::encode(dpk),
                str_field(row, "expected_decoded_pubkey_hex")
            );
        }
        count += 1;
    }

    for row in doc["ecdh_keypair"].as_array().unwrap() {
        let priv_bytes = from_hex(str_field(row, "private_key_hex"));
        let (pubkey, shared) = generate_ecdh_pair_with_private_key(&priv_bytes).unwrap();
        assert_eq!(hex::encode(&pubkey), str_field(row, "expected_pubkey_hex"));
        assert_eq!(
            hex::encode(&shared),
            str_field(row, "expected_shared_secret_hex")
        );
        assert_eq!(
            hex::encode(ecdh_shared_secret(&priv_bytes).unwrap()),
            str_field(row, "expected_shared_secret_hex")
        );
        assert_eq!(
            hex::encode(&shared[..16]),
            str_field(row, "expected_key16_hex")
        );
        assert_eq!(
            hex::encode(&shared[shared.len() - 16..]),
            str_field(row, "expected_iv16_hex")
        );
        count += 1;
    }

    for row in doc["lz4"].as_array().unwrap() {
        let cont = from_hex(str_field(row, "container_hex"));
        let got = lz4_decompress(&cont);
        if row["expect_err"].as_bool().unwrap() {
            assert!(got.is_err(), "expected lz4 err for {row}");
        } else {
            assert_eq!(
                got.unwrap(),
                from_hex(str_field(row, "expected_hex")),
                "row {row}"
            );
        }
        count += 1;
    }

    for row in doc["urlencode"].as_array().unwrap() {
        let pairs: Vec<(String, String)> = row["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    p[0].as_str().unwrap().to_owned(),
                    p[1].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let got = python_urlencode(&pairs);
        assert_eq!(got, str_field(row, "expected"));
        assert_eq!(
            got.as_bytes(),
            from_hex(str_field(row, "expected_hex")).as_slice()
        );
        count += 1;
    }

    for row in doc["upload_payload"].as_array().unwrap() {
        let payload: BTreeMap<String, String> =
            serde_json::from_value(row["payload"].clone()).unwrap();
        let ts = row["timestamp"].as_i64().unwrap();
        let got = make_upload_payload_at(&payload, ts);
        if row["expect_err"].as_bool().unwrap() {
            assert!(got.is_err(), "expected upload err for {row}");
        } else {
            let res = got.unwrap();
            assert_eq!(
                res.params.k_ec,
                str_field(&row["expected_params"], "k_ec"),
                "row {row}"
            );
            assert_eq!(hex::encode(&res.data), str_field(row, "expected_data_hex"));
            assert_eq!(
                res.form_plaintext,
                str_field(row, "expected_form_plaintext")
            );
            let expected_mut: BTreeMap<String, String> = row["expected_mutated_payload_str"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect();
            assert_eq!(res.mutated_payload, expected_mut);
        }
        count += 1;
    }
    eprintln!("local ECDH/token/LZ4/urlencode/upload cases passed: {count}");
}

#[test]
fn randomized_and_boundary_branches_no_panic() {
    use rand::RngCore;

    // Random ECDH keypairs: two parties derive matching shared secrets, default AES roundtrip.
    let (pub_a, sec_a) = generate_ecdh_pair().unwrap();
    let (pub_b, sec_b) = generate_ecdh_pair().unwrap();
    assert_eq!(pub_a.len(), 30);
    assert_eq!(pub_b.len(), 30);
    assert_eq!(sec_a.len(), 28);
    assert_eq!(sec_b.len(), 28);
    assert_ne!(sec_a, sec_b); // different random private keys -> distinct secrets vs fixed remote
    assert!(ecdh_shared_secret(&[]).is_err());
    assert!(ecdh_shared_secret(&[0u8; 28]).is_err()); // scalar zero invalid
    assert!(ecdh_shared_secret(&[0xffu8; 28]).is_err()); // >= curve order

    // Invalid AES keys/IVs and malformed LZ4 return Err rather than panic.
    assert!(aes_cbc_encrypt(b"x", &[0u8; 15], &[0u8; 16]).is_err());
    assert!(aes_cbc_encrypt(b"x", &[0u8; 16], &[0u8; 15]).is_err());
    assert!(aes_cbc_decrypt(b"12345", &[0u8; 16], &[0u8; 16]).is_err());
    assert!(lz4_decompress(&[0xff]).is_ok()); // <3 bytes -> ignored
    assert_eq!(lz4_block_decompress(b"\x30abc", 0x2000).unwrap(), b"abc");
    assert!(lz4_block_decompress(b"\x50abc", 0x2000).is_err()); // literal length overrun

    // Random explicit rand_keys produce deterministic, non-panicking RSA output.
    for n in [0usize, 1, 16, 117, 118, 350] {
        let mut rk = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut rk);
        let mut msg = vec![0u8; n];
        rand::rngs::OsRng.fill_bytes(&mut msg);
        let e1 = rsa_encrypt_with_rand_key(&msg, &rk).unwrap();
        let e2 = rsa_encrypt_with_rand_key(&msg, &rk).unwrap();
        assert_eq!(e1, e2); // fixed rand_key -> deterministic
        let _ = rsa_decrypt_with_rand_key(&e1, &rk); // may be Err by upstream design
        assert!(rsa_encrypt_with_rand_key(&msg, &[0u8; 3]).is_err());
    }

    // Malformed base64 / tokens / pickcodes never panic.
    for bad in [b"".as_slice(), b"!", b"====", b"QUJD", b"aGVsbG8"] {
        let _ = rsa_decrypt(bad);
        let _ = ecdh_decode_token(bad);
    }
    for s in [
        "\u{4e2d}\u{6587}abcd",
        "f",
        "fa",
        "a",
        "-999999999999999999999999",
        "1_2_3",
    ] {
        let _ = get_stable_point(s);
        let _ = is_valid_pickcode(s);
        let _ = pickcode_to_id(s);
        let _ = to_id(s);
        let _ = to_pickcode(s, "\u{4e2d}abc", "b");
    }

    // Stable point conversion roundtrip for all prefixes and random IDs.
    let prefixes = ["", "a", "b", "c", "d", "e", "fa", "fb", "fc", "fd", "fe"];
    for sp in ["0000", "0abc", "0123", "0xyz", "fa12abcd", "fb1234"] {
        let base_sp = get_stable_point(sp).unwrap();
        for p in prefixes {
            let pc = id_to_pickcode(123456789u64, sp, p).unwrap();
            assert_eq!(pickcode_to_id(&pc).unwrap(), BigInt::from(123456789u64));
            assert_eq!(get_stable_point(&pc).unwrap(), base_sp);
        }
    }

    // content_maybe_decrypt leaves plain JSON alone.
    assert_eq!(
        content_maybe_decrypt(br#"{"state":true}"#).unwrap(),
        br#"{"state":true}"#
    );
    assert!(content_maybe_decrypt(b"").is_err());
}
