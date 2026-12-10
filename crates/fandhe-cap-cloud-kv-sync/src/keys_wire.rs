//! `.m` が変わったキーを Rust へ渡す形の復号。キーごとに「長さ（u64・ネイティブエンディアン）+ UTF-8」を並べる。
//! 区切り文字を使わないため、キーにどの文字が入っても分かれない。

/// 並べたキーを復号する。途中で切れていたら、そこまでの完全なキーだけを返す。
pub(crate) fn decode_keys(mut bytes: &[u8]) -> Vec<String> {
    let mut keys = Vec::new();
    while let Some((len, rest)) = bytes.split_first_chunk::<8>() {
        let Some((key, rest)) = usize::try_from(u64::from_ne_bytes(*len))
            .ok()
            .and_then(|n| rest.split_at_checked(n))
        else {
            break;
        };
        keys.push(String::from_utf8_lossy(key).into_owned());
        bytes = rest;
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::decode_keys;

    fn encode(keys: &[&str]) -> Vec<u8> {
        keys.iter()
            .flat_map(|k| (k.len() as u64).to_ne_bytes().into_iter().chain(k.bytes()))
            .collect()
    }

    #[test]
    fn keys_with_newlines_and_empty_keys_stay_whole() {
        let keys = ["a\nb", "", "c"];
        assert_eq!(decode_keys(&encode(&keys)), keys);
    }

    #[test]
    fn truncated_input_keeps_only_complete_keys() {
        let mut b = encode(&["ok", "cut"]);
        b.truncate(b.len() - 1);
        assert_eq!(decode_keys(&b), ["ok"]);
        assert!(decode_keys(&[]).is_empty());
    }
}
