use agenttop::collector::tmux::{generate_nonce, parse_tmux_panes_output};

#[test]
fn parses_valid_multi_pane_output() {
    let n = generate_nonce();
    let stdout = format!(
        "{n}1201{n}work{n}0{n}0{n}editor{n}\n\
         {n}1202{n}work{n}1{n}2{n}tests{n}\n\
         {n}3300{n}ops{n}3{n}0{n}deploy{n}\n"
    );
    let map = parse_tmux_panes_output(&stdout, &n);
    assert_eq!(map.len(), 3);
    assert_eq!(map[&1201].session, "work");
    assert_eq!(map[&1201].window_name, "editor");
    assert_eq!(map[&1202].window_index, 1);
    assert_eq!(map[&1202].pane_index, 2);
    assert_eq!(map[&3300].session, "ops");
}

#[test]
fn rejects_adversarial_tab_newline_ansi_c1_injection_193() {
    let n = "__ATOPdeadbeef01234567__";
    // Adversarial window name attempts to inject fake tab/newline record for PID 99999,
    // plus CSI `\x1b[31m`, OSC `\x1b]0;evil\x07`, and C1 `\u{009B}2J` escape sequences!
    let evil_win_name = "dev\t\n99999\tfake\t0\t0\tpwned\x1b[31mRED\x1b]0;title\x07\u{009B}2J";
    let stdout = format!(
        "{n}4001{n}safe-sess{n}2{n}1{n}{evil_win_name}{n}\n\
         {n}4002{n}other{n}0{n}0{n}clean{n}\n"
    );

    let map = parse_tmux_panes_output(&stdout, n);

    // Must contain ONLY the 2 real panes, NEVER forged PID 99999!
    assert_eq!(map.len(), 2);
    assert!(!map.contains_key(&99999));

    let clean_name = &map[&4001].window_name;
    assert!(!clean_name.contains('\x1b'), "CSI/OSC ESC must be stripped");
    assert!(!clean_name.contains('\x07'), "BEL must be stripped");
    assert!(
        !clean_name
            .chars()
            .any(|c| (0x80..=0x9F).contains(&(c as u32))),
        "C1 controls must be stripped"
    );
    assert!(!clean_name.contains('\n'));
    assert!(!clean_name.contains('\t'));
    assert_eq!(map[&4002].session, "other");
}
