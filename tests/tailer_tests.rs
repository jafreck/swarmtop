use std::fs::{self, OpenOptions};
use std::io::Write;

use swarmtop::tailer::{MAX_LINE_BYTES, TailOutcome, TailerCache};
use tempfile::TempDir;

#[test]
fn tailer_append_partial_line_and_stat_short_circuit() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("events.jsonl");
    fs::write(&file, "{\"n\":1}\n{\"n\":2").unwrap();

    let mut cache: TailerCache<Vec<String>> = TailerCache::new();
    let r1 = cache
        .tail_file(&file, |st, line| st.push(line.to_string()))
        .unwrap();
    assert!(matches!(r1, TailOutcome::Updated { lines_read: 1, .. }));
    assert_eq!(cache.get(&file).unwrap().state, vec!["{\"n\":1}"]);

    // Complete the partial second line and add a third line
    let mut f = OpenOptions::new().append(true).open(&file).unwrap();
    f.write_all(b"}\n{\"n\":3}\n").unwrap();
    drop(f);

    let r2 = cache
        .tail_file(&file, |st, line| st.push(line.to_string()))
        .unwrap();
    assert!(matches!(r2, TailOutcome::Updated { lines_read: 2, .. }));
    assert_eq!(
        cache.get(&file).unwrap().state,
        vec!["{\"n\":1}", "{\"n\":2}", "{\"n\":3}"]
    );

    // Windows verifies file identity through a handle; no platform rereads unchanged contents.
    cache.metrics.reset();
    let r3 = cache
        .tail_file(&file, |st, line| st.push(line.to_string()))
        .unwrap();
    assert_eq!(r3, TailOutcome::Unchanged);
    assert_eq!(cache.metrics.opens(), u64::from(cfg!(windows)));
    assert_eq!(cache.metrics.bytes_read(), 0);
}

#[test]
fn tailer_handles_truncation_and_rotation() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("log.jsonl");
    fs::write(&file, "line-one-longer-payload\nline-two-longer-payload\n").unwrap();

    let mut cache: TailerCache<Vec<String>> = TailerCache::new();
    cache
        .tail_file(&file, |st, line| st.push(line.to_string()))
        .unwrap();
    assert_eq!(cache.get(&file).unwrap().state.len(), 2);

    // Truncate to shorter content -> cursor & state must reset cleanly
    fs::write(&file, "fresh\n").unwrap();
    cache
        .tail_file(&file, |st, line| st.push(line.to_string()))
        .unwrap();
    assert_eq!(cache.get(&file).unwrap().state, vec!["fresh"]);

    // Atomic rename rotation (new inode on Unix) -> resets cursor cleanly
    let replacement = tmp.path().join("log.jsonl.new");
    fs::write(&replacement, "rotated-line-with-more-bytes\n").unwrap();
    fs::rename(&replacement, &file).unwrap();

    cache
        .tail_file(&file, |st, line| st.push(line.to_string()))
        .unwrap();
    assert_eq!(
        cache.get(&file).unwrap().state,
        vec!["rotated-line-with-more-bytes"]
    );
}

#[test]
fn tailer_detects_regrowth_even_with_a_shared_suffix() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("log.jsonl");
    let common = "shared".repeat(1024);
    fs::write(&file, format!("old\n{common}\n")).unwrap();
    let mut cache = TailerCache::<Vec<String>>::new();
    let fold = |st: &mut Vec<String>, line: &str| st.push(line.to_owned());
    cache.tail_file(&file, fold).unwrap();

    fs::write(&file, format!("new\n{common}\nmore\n")).unwrap();
    cache.tail_file(&file, fold).unwrap();
    assert_eq!(cache.get(&file).unwrap().state, ["new", &common, "more"]);

    OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"latest\n")
        .unwrap();
    cache.metrics.reset();
    let outcome = cache.tail_file(&file, fold).unwrap();
    assert_eq!(
        outcome,
        TailOutcome::Updated {
            lines_read: 1,
            bytes_read: 7
        }
    );
    assert!(
        cache.metrics.bytes_read() < 1024,
        "must not rescan the large prefix on append"
    );
    assert_eq!(
        cache.get(&file).unwrap().state,
        ["new", &common, "more", "latest"]
    );
}

#[test]
fn tailer_detects_regrowth_past_partial_line_with_a_shared_header() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("log.jsonl");
    let common = "header".repeat(64);
    let partial = "x".repeat(80_000);
    fs::write(&file, format!("{common}\nold\n{partial}")).unwrap();
    let mut cache = TailerCache::<Vec<String>>::new();
    let fold = |st: &mut Vec<String>, line: &str| st.push(line.to_owned());
    cache.tail_file(&file, fold).unwrap();
    assert_eq!(cache.get(&file).unwrap().state, [&common, "old"]);

    fs::write(&file, format!("{common}\nnew\n{partial}\nlast")).unwrap();
    cache.tail_file(&file, fold).unwrap();
    assert_eq!(cache.get(&file).unwrap().state, [&common, "new", &partial]);

    OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b" line\n")
        .unwrap();
    let outcome = cache.tail_file(&file, fold).unwrap();
    assert!(matches!(
        outcome,
        TailOutcome::Updated { lines_read: 1, .. }
    ));
    assert_eq!(
        cache.get(&file).unwrap().state,
        [&common, "new", &partial, "last line"]
    );
}

#[test]
fn tailer_replays_equal_length_modified_file_even_when_only_middle_changed() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("log.jsonl");
    let common = "header".repeat(64);
    for suffix in ["", "unfinished"] {
        fs::write(&file, format!("{common}\nold\n{common}\n{suffix}")).unwrap();
        OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
            .unwrap();
        let mut cache = TailerCache::<Vec<String>>::new();
        let fold = |st: &mut Vec<String>, line: &str| st.push(line.to_owned());
        cache.tail_file(&file, fold).unwrap();

        fs::write(&file, format!("{common}\nnew\n{common}\n{suffix}")).unwrap();
        cache.tail_file(&file, fold).unwrap();
        assert_eq!(cache.get(&file).unwrap().state, [&common, "new", &common]);
    }
}

#[test]
fn tailer_rotation_with_identical_metadata_restarts_from_beginning() {
    #[cfg(windows)]
    use std::os::windows::fs::FileTimesExt;

    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("events.jsonl");
    let replacement = tmp.path().join("replacement.jsonl");
    let timestamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let times = fs::FileTimes::new().set_modified(timestamp);
    #[cfg(windows)]
    let times = times.set_created(timestamp);
    fs::write(&file, "old-one\n").unwrap();
    OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_times(times)
        .unwrap();
    let original = fs::metadata(&file).unwrap();

    let mut cache: TailerCache<Vec<String>> = TailerCache::new();
    cache
        .tail_file(&file, |state, line| state.push(line.to_string()))
        .unwrap();
    fs::write(&replacement, "new-two\n").unwrap();
    fs::rename(&replacement, &file).unwrap();
    OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_times(times)
        .unwrap();
    let rotated = fs::metadata(&file).unwrap();
    assert_eq!(original.len(), rotated.len());
    assert_eq!(original.modified().unwrap(), rotated.modified().unwrap());
    #[cfg(windows)]
    assert_eq!(original.created().unwrap(), rotated.created().unwrap());

    let result = cache
        .tail_file(&file, |state, line| state.push(line.to_string()))
        .unwrap();
    assert!(matches!(result, TailOutcome::Updated { lines_read: 1, .. }));
    assert_eq!(cache.get(&file).unwrap().state, vec!["new-two"]);

    let mut writer = OpenOptions::new().append(true).open(&file).unwrap();
    writer.write_all(b"appended\n").unwrap();
    drop(writer);
    cache
        .tail_file(&file, |state, line| state.push(line.to_string()))
        .unwrap();
    assert_eq!(cache.get(&file).unwrap().state, vec!["new-two", "appended"]);
}

#[test]
fn tailer_invalid_utf8_lossy_and_oversized_line_cap() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("mixed.jsonl");

    let mut f = fs::File::create(&file).unwrap();
    // Invalid UTF-8 bytes followed by valid line
    f.write_all(b"bad-\xff-\xfe-utf8\n").unwrap();
    // Oversized line (> 16 MiB)
    let chunk = vec![b'a'; 1024 * 1024];
    for _ in 0..((MAX_LINE_BYTES / (1024 * 1024)) + 1) {
        f.write_all(&chunk).unwrap();
    }
    f.write_all(b"\n").unwrap();
    // Valid line after the oversized line
    f.write_all(b"after-giant\n").unwrap();
    drop(f);

    let mut cache: TailerCache<Vec<String>> = TailerCache::new();
    cache
        .tail_file(&file, |st, line| st.push(line.to_string()))
        .unwrap();

    let cursor = cache.get(&file).unwrap();
    assert_eq!(cursor.oversized_lines_skipped, 1);
    assert_eq!(cursor.state.len(), 2);
    assert!(cursor.state[0].contains("bad-"));
    assert_eq!(cursor.state[1], "after-giant");

    OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"new\n")
        .unwrap();
    let result = cache.tail_file(&file, |st, l| st.push(l.into())).unwrap();
    assert!(matches!(result, TailOutcome::Updated { lines_read: 1, .. }));
    assert_eq!(cache.get(&file).unwrap().oversized_lines_skipped, 1);
}

#[cfg(unix)]
#[test]
fn tailer_rejects_symlinks() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let real = tmp.path().join("real.jsonl");
    let link = tmp.path().join("link.jsonl");
    fs::write(&real, "{\"ok\":true}\n").unwrap();
    symlink(&real, &link).unwrap();

    let mut cache: TailerCache<Vec<String>> = TailerCache::new();
    let err = cache.tail_file(&link, |st, l| st.push(l.to_string()));
    assert!(err.is_err(), "Symlinks MUST be rejected by tailer");
}
