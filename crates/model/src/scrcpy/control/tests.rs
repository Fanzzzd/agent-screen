use super::*;

#[test]
fn keycode_matches_control_msg_c() {
    assert_eq!(
        inject_keycode(KeyAction::Up, 66, 5, 0x41),
        vec![0, 1, 0, 0, 0, 66, 0, 0, 0, 5, 0, 0, 0, 0x41]
    );
}

#[test]
fn text_is_length_prefixed_and_cut_on_a_char_boundary() {
    assert_eq!(
        inject_text("hello"),
        vec![1, 0, 0, 0, 5, b'h', b'e', b'l', b'l', b'o']
    );
    let long = format!("{}é", "a".repeat(299));
    let msg = inject_text(&long);
    assert_eq!(&msg[1..5], &299u32.to_be_bytes());
    assert_eq!(msg.len(), 5 + 299);
}

#[test]
fn touch_matches_control_msg_c() {
    let msg = inject_touch(
        TouchAction::Move,
        POINTER_ID_GENERIC_FINGER,
        Position {
            x: 100,
            y: 200,
            width: 1080,
            height: 1920,
        },
        1.0,
        0,
        0,
    );
    assert_eq!(
        msg,
        vec![
            2, 2, // type, action
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, // pointer id
            0, 0, 0, 100, 0, 0, 0, 200, 0x04, 0x38, 0x07, 0x80, // position
            0xff, 0xff, // pressure 1.0
            0, 0, 0, 0, 0, 0, 0, 0, // action button, buttons
        ]
    );
    assert_eq!(msg.len(), 32);
}

#[test]
fn scroll_normalizes_to_sixteen_notches() {
    let p = Position {
        x: 260,
        y: 1026,
        width: 1080,
        height: 1920,
    };
    let msg = inject_scroll(p, 16.0, -1.0, 0);
    assert_eq!(msg.len(), 21);
    assert_eq!(msg[0], 3);
    assert_eq!(&msg[1..5], &260i32.to_be_bytes());
    assert_eq!(&msg[13..15], &0x7fffi16.to_be_bytes());
    assert_eq!(&msg[15..17], &(-2048i16).to_be_bytes());
    // Beyond 16 notches clamps.
    let msg = inject_scroll(p, -40.0, 0.0, 0);
    assert_eq!(&msg[13..15], &(-32768i16).to_be_bytes());
}

#[test]
fn fixed_point_matches_the_client() {
    assert_eq!(float_to_u16fp(0.0), 0);
    assert_eq!(float_to_u16fp(0.5), 0x8000);
    assert_eq!(float_to_u16fp(1.0), 0xffff);
    assert_eq!(float_to_i16fp(1.0), 0x7fff);
    assert_eq!(float_to_i16fp(-1.0), -0x8000);
    assert_eq!(float_to_i16fp(0.5), 0x4000);
}

#[test]
fn back_or_screen_on_is_two_bytes() {
    assert_eq!(back_or_screen_on(KeyAction::Down), vec![4, 0]);
    assert_eq!(back_or_screen_on(KeyAction::Up), vec![4, 1]);
    assert_eq!(reset_video(), vec![17]);
}

#[test]
fn text_chunks_fit_one_message_each() {
    let text = "x".repeat(650);
    let chunks = text_chunks(&text);
    assert_eq!(
        chunks.iter().map(|c| c.len()).collect::<Vec<_>>(),
        vec![300, 300, 50]
    );
    assert!(text_chunks("").is_empty());
}

#[test]
fn only_ascii_text_is_injectable() {
    assert!(injectable_text("Hello, 100% sure!"));
    assert!(!injectable_text("Hello\nworld"));
    assert!(!injectable_text("col1\tcol2"));
    assert!(!injectable_text("你好"));
    assert!(!injectable_text("café"));
    assert!(!injectable_text("\u{1b}"));
    assert!(!injectable_text(""));
}

#[test]
fn set_clipboard_matches_control_msg_c_and_handles_unicode() {
    let msg = set_clipboard(0, true, "你好!");
    let expected_text = "你好!".as_bytes();
    assert_eq!(msg.len(), 14 + expected_text.len());
    assert_eq!(msg[0], 9);
    assert_eq!(&msg[1..9], &0u64.to_be_bytes());
    assert_eq!(msg[9], 1);
    assert_eq!(
        &msg[10..14],
        &u32::try_from(expected_text.len()).unwrap().to_be_bytes()
    );
    assert_eq!(&msg[14..], expected_text);

    assert_eq!(
        clipboard_text_chunks("你好\r\n世界\r第二行\t🎉").unwrap(),
        vec!["你好\n世界\n第二行\t🎉".to_string()]
    );
    assert!(validate_clipboard_text("你好\r\n世界\t🎉").is_ok());
    assert!(validate_clipboard_text("bad\u{0}nul").is_err());
    assert!(clipboard_text_chunks("bad\u{0}nul").is_err());
    assert!(clipboard_text_chunks("bad\u{1b}esc").is_err());

    // Chunks stay within SET_CLIPBOARD_CHUNK_LEN (32 KiB) on UTF-8 boundaries.
    let big = "你".repeat(12_000); // 36,000 bytes
    let chunks = clipboard_text_chunks(&big).unwrap();
    assert_eq!(chunks.len(), 2);
    assert!(chunks.iter().all(|c| c.len() <= SET_CLIPBOARD_CHUNK_LEN));
    assert_eq!(chunks.concat(), big);
}
