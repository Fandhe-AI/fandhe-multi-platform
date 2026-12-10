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
pub mod activity_recognition_show;
pub mod age_range_check;
pub mod alarm_show;
pub mod app_attest_show;
pub mod app_badge_set;
pub mod app_lifecycle_show;
pub mod app_progress_attention_show;
pub mod ar_show;
pub mod camera_capture;
pub mod camera_preview_stream_show;
pub mod confirm_dialog;
pub mod list_detail;
pub mod memory_pressure_show;
pub mod schema_example_fixture;

pub mod form;
pub mod settings;

pub mod storage_note;

pub mod http_fetch;
pub mod http_request;
pub mod human_presence_read;

pub mod tilt_ball;

pub mod clipboard_text;
pub mod cloud_db_sync_note;

pub mod cloud_kv_sync_edit;

pub mod tts_speak;

pub mod file_pick;

pub mod location_show;

pub mod geocoding_search_show;

pub mod geofence_show;

pub mod share_text;

pub mod biometric_check;

pub mod text_scale_preview;

pub mod credential_vault;

pub mod game_center_sign_in;
pub mod gamepad_show;

pub mod mic_record;

pub mod tsv_import;

pub mod notification_send;

pub mod drag_drop;

pub mod speech_recognize;

pub mod sound_classification_show;

pub mod checkbox_list;
pub mod display_widgets;

pub mod icons;

pub mod containers;

pub mod menu_tabs;

pub mod row_actions;

pub mod row_images;

pub mod background_task;

pub mod background_download;
pub mod background_upload;
pub mod deep_link_show;
pub mod file_association_show;
pub mod quick_settings_tile_show;
pub mod share_receive_show;
pub mod spotlight_index;
pub mod system_tray;
pub mod url_scheme_show;
pub mod usb_device_show;
pub mod user_idle_show;
pub mod uwb_ranging_show;
pub mod video_capture_show;
pub mod video_transcode;
pub mod volume_control_show;

pub mod accessibility_prefs_show;
pub mod audio_devices_show;
pub mod audio_play;
pub mod audio_session_show;
pub mod barcode_scan;
pub mod ble_peripheral;
pub mod ble_scan;
pub mod bluetooth_classic_show;
pub mod calendar_add;
pub mod call_ui_show;
pub mod capture_protection_show;
pub mod car_display_show;
pub mod cast_show;
pub mod companion_device_show;
pub mod compass_show;
pub mod compose_mail_sms;
pub mod device_identifier_show;
pub mod device_info_show;
pub mod digital_credentials;
pub mod display_refresh_hdr_show;
pub mod document_scan_show;
pub mod environment_sensors_show;
pub mod external_app_launch_show;
pub mod file_provider_show;
pub mod file_watch_show;
pub mod flashlight_toggle;
pub mod focus_mode_status_show;
pub mod foldable_posture_show;
pub mod fullscreen_toggle;
pub mod global_hotkey;
pub mod haptics_tap;
pub mod health_steps_read;
pub mod home_widget_show;
pub mod image_generation_show;
pub mod image_recognize;
pub mod in_app_browser_show;
pub mod in_app_review;
pub mod lan_discover;
pub mod launch_at_login_show;
pub mod live_activity_show;
pub mod local_fonts_show;
pub mod managed_app_config_show;
pub mod map_view_show;
pub mod media_transcode;
pub mod midi_show;
pub mod ml_infer;
pub mod motion_raw_sensors_show;
pub mod multi_display_show;
pub mod music_library_list;
pub mod network_status_show;
pub mod nfc_card_emulation_show;
pub mod nfc_read;
pub mod nlp_segment;
pub mod on_device_llm;
pub mod open_in_shell;
pub mod open_system_settings_show;
pub mod otp_input;
pub mod passkey_signin;
pub mod payment_request;
pub mod pdf_first_page;
pub mod pedometer_read;
pub mod peer_connect;
pub mod photo_pick;
pub mod photo_save;
pub mod pip_show;
pub mod power_state_show;
pub mod print_page;
pub mod print_screen_page;
pub mod safe_area_insets_show;
pub mod spell_check;
pub mod system_accent_color_show;
pub mod system_sound_beep;
pub mod translation;
pub mod wake_lock_toggle;
pub mod wifi_connect_show;
pub mod wifi_info_show;
pub mod window_management_show;

pub mod contact_pick;

pub mod eye_dropper_pick;

pub mod color_picker_pick;

pub mod file_preview_show;

pub mod radio_control_show;

pub mod removable_storage_show;
pub mod scanner_devices_import;
pub mod screen_brightness_show;
pub mod screen_capture;
pub mod screen_orientation_show;
pub mod serial_port_show;
pub mod sleep_lock_events_show;
pub mod smart_home_list;

pub mod pen_draw;

pub mod per_app_language_show;

pub mod web_auth_session_demo;

pub mod wallpaper_set;

pub mod recent_documents_show;
