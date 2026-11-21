//! ブラウザの値（`navigator.onLine`・`navigator.connection.type`）を契約の [`NetworkSnapshot`] へ写す純関数（#1456）。
//! ブラウザ API に触れないため wasm32 の外でもテストする。呼び出し元は `web.rs` の読み取り。

use crate::contract::{ConnectionKind, NetworkSnapshot};

/// `onLine=false` は種別によらず接続なし。`type="none"` は `onLine` と矛盾するので接続ありにせず不明。
/// 知らない種別・種別なしは `ConnectionKind::Unknown`。従量制を示す API は無いので `metered` は常に `None`。
pub(crate) fn snapshot_from(on_line: bool, conn_type: Option<&str>) -> NetworkSnapshot {
    if !on_line {
        return NetworkSnapshot::Offline;
    }
    let kind = match conn_type {
        Some("none") => return NetworkSnapshot::Unknown,
        Some("wifi") => ConnectionKind::Wifi,
        Some("cellular") => ConnectionKind::Cellular,
        Some("ethernet") => ConnectionKind::Ethernet,
        Some("bluetooth" | "wimax" | "other" | "mixed") => ConnectionKind::Other,
        _ => ConnectionKind::Unknown,
    };
    NetworkSnapshot::Online {
        kind,
        metered: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn online(kind: ConnectionKind) -> NetworkSnapshot {
        NetworkSnapshot::Online {
            kind,
            metered: None,
        }
    }

    #[test]
    fn offline_wins_over_type() {
        assert_eq!(snapshot_from(false, None), NetworkSnapshot::Offline);
        assert_eq!(snapshot_from(false, Some("wifi")), NetworkSnapshot::Offline);
    }

    #[test]
    fn none_type_is_never_online() {
        assert_eq!(snapshot_from(true, Some("none")), NetworkSnapshot::Unknown);
    }

    #[test]
    fn kinds_map() {
        assert_eq!(
            snapshot_from(true, Some("wifi")),
            online(ConnectionKind::Wifi)
        );
        assert_eq!(
            snapshot_from(true, Some("cellular")),
            online(ConnectionKind::Cellular)
        );
        assert_eq!(
            snapshot_from(true, Some("ethernet")),
            online(ConnectionKind::Ethernet)
        );
        for t in ["bluetooth", "wimax", "other", "mixed"] {
            assert_eq!(snapshot_from(true, Some(t)), online(ConnectionKind::Other));
        }
        for t in [Some("unknown"), None, Some("<script>")] {
            assert_eq!(snapshot_from(true, t), online(ConnectionKind::Unknown));
        }
    }
}
