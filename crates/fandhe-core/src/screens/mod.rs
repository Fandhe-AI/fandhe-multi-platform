//! 登録した画面を切り替えて起動するための画面モジュールの置き場。
//!
//! `ui::mod.rs` は大半がドキュメンテーションコメントのため、生成 AI に全文再出力させると
//! doc 消失・再エクスポート欠落のリスクが高い。そのため AI が生成した画面はここへ 1 画面 1 ファイルとして置き、
//! 本ファイルには `pub mod <snake_case>;` を 1 行ずつ追加するだけにとどめる（`ui::mod.rs` には
//! 手を入れない）。画面ファイルの内部では `ui::{Screen, Node}` と `state` の
//! 公開 API のみを使う（`docs/ai/SCHEMA.md` の型制約に従う）。

// `pub mod schema_example_fixture;` は SCHEMA.md の画面本体例が `screens/` 配下でコンパイルできることを
// 固定化する参照実装。`examples/`・`tests/` は別クレートとして公開 API しか参照できないため、`#[cfg(test)]`
// 限定ではなく `pub mod` にしている。例の画面名 `todo` を使うと、AI が同名の画面を生成したとき
// `pub mod todo;` と二重定義になりコンパイル不能になるため、生成対象と衝突しない名前にする。
/// 型サンプル「行動認識（歩行・乗車等）」。
pub mod activity_recognition_show;
/// 型サンプル「アラーム・正確な時刻の予約」。
pub mod alarm_show;
/// 型サンプル「端末・アプリの真正性証明」。
pub mod app_attest_show;
/// 端末機能の型サンプル「バッジの設定」。
pub mod app_badge_set;
/// 型サンプル「アプリの前面・背面」。
pub mod app_lifecycle_show;
/// 端末機能の型サンプル「Dock・タスクバーの進捗表示と注意喚起」。
pub mod app_progress_attention_show;
/// 型サンプル「AR 表示」。
pub mod ar_show;
/// 端末機能の型サンプル「カメラ撮影」。
pub mod camera_capture;
/// 型サンプル「カメラのライブ映像」。
pub mod camera_preview_stream_show;
pub mod confirm_dialog;
pub mod list_detail;
/// 型サンプル「メモリ逼迫・負荷」。
pub mod memory_pressure_show;
pub mod schema_example_fixture;

/// 型サンプル「フォーム」。
pub mod form;
pub mod settings;

/// 型サンプル「メモ保存」。
pub mod storage_note;

/// 型サンプル「HTTP 取得」。
pub mod http_fetch;
/// 端末機能「HTTP の送信」。
pub mod http_request;
/// 型サンプル「人の在席・離席の検知」。
pub mod human_presence_read;

/// 型サンプル「傾きで玉が転がる」。
pub mod tilt_ball;

/// 型サンプル「クリップボード」。
pub mod clipboard_text;

/// 型サンプル「読み上げ」。
pub mod tts_speak;

/// 型サンプル「ファイル選択」。
pub mod file_pick;

/// 型サンプル「位置情報」。
pub mod location_show;

/// 型サンプル「住所の座標変換」。
pub mod geocoding_search_show;

/// 型サンプル「ジオフェンス」。
pub mod geofence_show;

/// 型サンプル「共有」。
pub mod share_text;

/// 型サンプル「生体認証」。
pub mod biometric_check;

/// 型サンプル「文字サイズ追従」。
pub mod text_scale_preview;

/// 型サンプル「資格情報」。
pub mod credential_vault;

/// 型サンプル「ゲームコントローラ」。
pub mod gamepad_show;

/// 型サンプル「マイク録音」。
pub mod mic_record;

/// 型サンプル「TSV 読み込み」。
pub mod tsv_import;

/// 型サンプル「通知」。
pub mod notification_send;

/// 型サンプル「ドラッグ & ドロップ」。
pub mod drag_drop;

/// 型サンプル「音声認識」。
pub mod speech_recognize;

/// 型サンプル「環境音の分類」。
pub mod sound_classification_show;

/// 型サンプル「チェックボックス一覧」。
pub mod checkbox_list;
/// 表示専用部品の確認用画面。
pub mod display_widgets;

/// `icon` / `icon_bound` の確認用画面。
pub mod icons;

/// `Stack`・`Grid`・`Card`・`Tooltip` の確認用画面。
pub mod containers;

/// `menu`・`tabs` の確認用画面。
pub mod menu_tabs;

/// 一覧の行内に複数の操作を横に並べる例「行の操作」。
pub mod row_actions;

/// 一覧の行ごとの画像と、時間で変わる表示の確認用画面。
pub mod row_images;

/// 型サンプル「バックグラウンド処理」。
pub mod background_task;

/// 型サンプル「バックグラウンドダウンロード」。
pub mod background_download;
/// 型サンプル「バックグラウンド送信」。
pub mod background_upload;
/// 型サンプル「ディープリンク」。
pub mod deep_link_show;
/// 型サンプル「ファイルの関連付け」。
pub mod file_association_show;
/// 型サンプル「クイック設定タイル・コントロール」。
pub mod quick_settings_tile_show;
/// 型サンプル「共有の受け取り」。
pub mod share_receive_show;
/// 型サンプル「OS の検索への登録」。
pub mod spotlight_index;
/// 型サンプル「システムトレイ」。
pub mod system_tray;
/// 型サンプル「カスタム URL scheme」。
pub mod url_scheme_show;
/// 型サンプル「USB 機器」。
pub mod usb_device_show;
/// 型サンプル「無操作時間の検知」。
pub mod user_idle_show;
/// 型サンプル「UWB による距離・方向」。
pub mod uwb_ranging_show;
/// 型サンプル「動画の撮影」。
pub mod video_capture_show;
/// 型サンプル「動画の変換」。
pub mod video_transcode;
/// 型サンプル「システム音量」。
pub mod volume_control_show;

/// 型サンプル「アクセシビリティ設定の追従」。
pub mod accessibility_prefs_show;
/// 型サンプル「音声デバイス」。
pub mod audio_devices_show;
/// 型サンプル「音声の再生」。
pub mod audio_play;
/// 型サンプル「音声の割り込み・セッション種別」。
pub mod audio_session_show;
/// 型サンプル「バーコード・QR 読み取り」。
pub mod barcode_scan;
/// 型サンプル「BLE の周辺機器役」。
pub mod ble_peripheral;
/// 型サンプル「BLE スキャン」。
pub mod ble_scan;
/// 型サンプル「Bluetooth Classic」。
pub mod bluetooth_classic_show;
/// 型サンプル「予定の追加」。
pub mod calendar_add;
/// 型サンプル「通話 UI 統合」。
pub mod call_ui_show;
/// 型サンプル「画面キャプチャの防止・検知」。
pub mod capture_protection_show;
/// 型サンプル「車載ディスプレイ」。
pub mod car_display_show;
/// 型サンプル「外部機器への再生」。
pub mod cast_show;
/// 型サンプル「付属機器のペアリング」。
pub mod companion_device_show;
/// 型サンプル「方位（コンパス）」。
pub mod compass_show;
/// 型サンプル「メール・SMS の作成」。
pub mod compose_mail_sms;
/// 型サンプル「アプリ・端末の識別子」。
pub mod device_identifier_show;
/// 型サンプル「端末・OS 情報」。
pub mod device_info_show;
/// 型サンプル「デジタル身分証の提示要求」。
pub mod digital_credentials;
/// 型サンプル「画面のリフレッシュレート・HDR・広色域」。
pub mod display_refresh_hdr_show;
/// 型サンプル「書類スキャン」。
pub mod document_scan_show;
/// 型サンプル「気圧・照度・近接」。
pub mod environment_sensors_show;
/// 型サンプル「電話発信・地図など他アプリの起動」。
pub mod external_app_launch_show;
/// 型サンプル「クラウド保存先として OS のファイル画面に出る」。
pub mod file_provider_show;
/// 型サンプル「フォルダの変更監視」。
pub mod file_watch_show;
/// 型サンプル「ライト（トーチ）」。
pub mod flashlight_toggle;
/// 型サンプル「集中モードの状態」。
pub mod focus_mode_status_show;
/// 型サンプル「折りたたみの姿勢」。
pub mod foldable_posture_show;
/// 型サンプル「全画面表示」。
pub mod fullscreen_toggle;
/// 型サンプル「グローバルホットキー」。
pub mod global_hotkey;
/// 型サンプル「触覚フィードバック」。
pub mod haptics_tap;
/// 型サンプル「ヘルスケアの歩数」。
pub mod health_steps_read;
/// 型サンプル「ホーム画面ウィジェット」。
pub mod home_widget_show;
/// 型サンプル「端末内での画像生成」。
pub mod image_generation_show;
/// 型サンプル「画像の文字認識」。
pub mod image_recognize;
/// 型サンプル「アプリ内ブラウザ」。
pub mod in_app_browser_show;
/// 型サンプル「アプリ内レビュー依頼」。
pub mod in_app_review;
/// 型サンプル「LAN のサービス探索」。
pub mod lan_discover;
/// 型サンプル「ログイン時の自動起動」。
pub mod launch_at_login_show;
/// 型サンプル「ライブアクティビティ」。
pub mod live_activity_show;
/// 型サンプル「OS 搭載フォント」。
pub mod local_fonts_show;
/// 型サンプル「MDM の管理アプリ設定」。
pub mod managed_app_config_show;
/// 型サンプル「地図表示」。
pub mod map_view_show;
/// 型サンプル「動画・音声の変換」。
pub mod media_transcode;
/// 型サンプル「MIDI 入力」。
pub mod midi_show;
/// 型サンプル「機械学習モデル推論」。
pub mod ml_infer;
/// 型サンプル「ジャイロ・磁気・線形加速度」。
pub mod motion_raw_sensors_show;
/// 型サンプル「複数ディスプレイ」。
pub mod multi_display_show;
/// 型サンプル「音楽ライブラリ」。
pub mod music_library_list;
/// 型サンプル「ネットワーク接続状態」。
pub mod network_status_show;
/// 型サンプル「NFC カードエミュレーション」。
pub mod nfc_card_emulation_show;
/// 型サンプル「NFC タグ読み取り」。
pub mod nfc_read;
/// 型サンプル「単語分割」。
pub mod nlp_segment;
/// 型サンプル「端末内 LLM」。
pub mod on_device_llm;
/// 型サンプル「既定アプリで開く・ファイルマネージャーで表示」。
pub mod open_in_shell;
/// 型サンプル「OS の設定画面を開く」。
pub mod open_system_settings_show;
/// 型サンプル「ワンタイムコードの入力」。
pub mod otp_input;
/// 型サンプル「パスキー・サインイン連携」。
pub mod passkey_signin;
/// 型サンプル「物・サービスの決済」。
pub mod payment_request;
/// 型サンプル「PDF 表示」。
pub mod pdf_first_page;
/// 型サンプル「歩数」。
pub mod pedometer_read;
/// 型サンプル「近くの端末との直接通信」。
pub mod peer_connect;
/// 型サンプル「写真選択」。
pub mod photo_pick;
/// 型サンプル「写真の保存」。
pub mod photo_save;
/// 型サンプル「ピクチャ・イン・ピクチャ」。
pub mod pip_show;
/// 型サンプル「電源状態」。
pub mod power_state_show;
/// 型サンプル「印刷」。
pub mod print_page;
/// 型サンプル「画面の印刷」。
pub mod print_screen_page;
/// 型サンプル「セーフエリア」。
pub mod safe_area_insets_show;
/// 型サンプル「スペルチェック」。
pub mod spell_check;
/// 型サンプル「システムのアクセント色」。
pub mod system_accent_color_show;
/// 型サンプル「システムの効果音」。
pub mod system_sound_beep;
/// 型サンプル「端末内翻訳」。
pub mod translation;
/// 型サンプル「画面スリープの抑止」。
pub mod wake_lock_toggle;
/// 型サンプル「指定した Wi-Fi への接続」。
pub mod wifi_connect_show;
/// 型サンプル「Wi-Fi 情報」。
pub mod wifi_info_show;
/// 型サンプル「ウィンドウ管理」。
pub mod window_management_show;

/// 型サンプル「連絡先選択」。
pub mod contact_pick;

/// 型サンプル「画面のスポイト」。
pub mod eye_dropper_pick;

/// 型サンプル「システムの色選択ダイアログ」。
pub mod color_picker_pick;

/// 型サンプル「ファイル・動画のプレビューとサムネイル」。
pub mod file_preview_show;

/// 型サンプル「無線の状態と切り替え」。
pub mod radio_control_show;

/// 型サンプル「外部ストレージの着脱」。
pub mod removable_storage_show;
/// 型サンプル「スキャナー・カメラ機器からの取り込み」。
pub mod scanner_devices_import;
/// 型サンプル「画面の明るさ」。
pub mod screen_brightness_show;
/// 型サンプル「画面の録画・キャプチャ」。
pub mod screen_capture;
/// 型サンプル「画面の向き」。
pub mod screen_orientation_show;
/// 型サンプル「シリアルポート」。
pub mod serial_port_show;
/// 型サンプル「スリープ・ロックの通知」。
pub mod sleep_lock_events_show;
/// 型サンプル「スマートホーム」。
pub mod smart_home_list;

/// 型サンプル「ペン・筆圧で描く」。
pub mod pen_draw;

/// 型サンプル「アプリの言語」。
pub mod per_app_language_show;

/// 型サンプル「OAuth 用の Web 認証セッション」。
pub mod web_auth_session_demo;

/// 型サンプル「壁紙・ロック画面の設定」。
pub mod wallpaper_set;

/// 型サンプル「最近使った項目への登録」。
pub mod recent_documents_show;
