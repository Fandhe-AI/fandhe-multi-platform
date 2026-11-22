//! `matchMedia` の結果を「はい・いいえ・取れない」へ写す純関数（全ターゲット）。
//!
//! accessibility-prefs・display-refresh-hdr の Web 実装が共有する（#1485 で `fandhe-web-dom` の
//! `accessibility_prefs::pref_from` から移した）。ブラウザには触れないので native でもテストできる。

/// 肯定クエリ `pos` と否定クエリ（`no-preference` 等）`neg` の `matchMedia` の結果（`media()`, `matches()`）を写す。
/// null・`"not all"`（構文が無効）・両方偽（未知の特性は構文が有効でも偽になる）は `None`（取れない）。
/// 否定側だけが真なら `Some(false)`。
pub fn media_pref(pos: Option<(&str, bool)>, neg: Option<(&str, bool)>) -> Option<bool> {
    match (pos, neg) {
        (Some((pm, pb)), Some((nm, nb))) if pm != "not all" && nm != "not all" && (pb || nb) => {
            Some(pb)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_media_is_none() {
        let m = Some(("(x)", false));
        assert_eq!(media_pref(None, m), None);
        assert_eq!(media_pref(m, None), None);
        assert_eq!(media_pref(Some(("not all", false)), m), None);
        // 未対応特性: 構文は有効で media は保たれるが、肯定・否定とも偽。
        assert_eq!(media_pref(m, m), None);
    }

    #[test]
    fn known_media_passes_matches() {
        let t = Some(("(x)", true));
        let f = Some(("(x)", false));
        assert_eq!(media_pref(t, f), Some(true));
        assert_eq!(media_pref(f, t), Some(false));
    }
}
