use crate::{
    ActionKind, BeginSubtitleTranslationParams, EnhancementOutcome, PluginHost, ReadyEffect,
    installation::{Approval, Installer},
    ledger::Ledger,
    package::{Package, Provenance},
    subtitle_transfer::{SubtitleBindingContext, SubtitleTransferRegistry},
};
use iris_api::v2::{
    Capability, ErrorCode, Generation, HostEvent, Id, SubtitleTransferMode, SubtitleTransferSpec,
    enhance::SubtitleFormat,
};
use iris_core::vault::CredentialVault;
use std::{
    collections::BTreeSet,
    io::{Cursor, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "iris-sub-transfer-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if self.0.starts_with(std::env::temp_dir()) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[track_caller]
fn wait(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !check() {
        assert!(
            Instant::now() < deadline,
            "timed out in subtitle transfer test"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn esc_wat_bytes(s: &str) -> String {
    s.bytes().map(|b| format!("\\{b:02x}")).collect()
}

fn zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, bytes) in entries {
        writer.start_file(*name, opts).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

struct LoopbackServer {
    port: u16,
    hits: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<String>>>,
    release: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl LoopbackServer {
    fn start(hold_responses: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let release = Arc::new(AtomicBool::new(!hold_responses));
        let stop = Arc::new(AtomicBool::new(false));
        let (h, b, rel, st) = (hits.clone(), bodies.clone(), release.clone(), stop.clone());
        let join = std::thread::spawn(move || {
            while !st.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => handle_http_post(stream, &h, &b, &rel, &st),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            hits,
            bodies,
            release,
            stop,
            join: Some(join),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::Acquire)
    }

    fn bodies(&self) -> Vec<String> {
        self.bodies.lock().unwrap().clone()
    }

    fn release_responses(&self) {
        self.release.store(true, Ordering::Release);
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.release.store(true, Ordering::Release);
        self.stop.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn handle_http_post(
    mut stream: TcpStream,
    hits: &AtomicUsize,
    bodies: &Mutex<Vec<String>>,
    release: &AtomicBool,
    stop: &AtomicBool,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            }
        }
    };
    let head = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
    let content_len = head
        .lines()
        .find_map(|l| {
            l.strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    while raw.len() < header_end + content_len {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    }
    let body = String::from_utf8_lossy(&raw[header_end..(header_end + content_len).min(raw.len())])
        .into_owned();
    bodies.lock().unwrap().push(body);
    hits.fetch_add(1, Ordering::AcqRel);

    while !release.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let resp_body = b"WEBVTT\n\n00:00.000 --> 00:02.000\nTranslated by Server A\n";
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/vtt\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp_body.len()
    );
    let _ = stream.write_all(resp_body);
    let _ = stream.flush();
}

/// Builds a real WAT guest exercising `HostMediated` subtitle translation:
/// 1. On `SubtitleTranslateRequest`:
///    - Verifies `host_blob_len(source_blob) < 0` (traps if plaintext ever entered Wasm memory!).
///    - Creates payload template blob `{"text":"{{subtitle}}"}` via `host_blob_new`.
///    - Emits THREE `ExecuteScopedSubtitleTransfer` commands:
///      (a) unapproved Server B URL (must be denied; Server B hits == 0),
///      (b) approved Server A URL (must succeed; Server A hits == 1 with substituted plaintext),
///      (c) replay of approved Server A URL (must be denied; single-use!).
/// 2. On `SubtitleTransferCompleted` containing `"status":200`:
///    - Creates translated VTT blob via `host_blob_new` and emits `SubmitTranslatedSubtitle`
///      (saving `request_id` in linear memory for later replay testing).
/// 3. On `Command { id: "replay_submit" }`:
///    - Re-emits `SubmitTranslatedSubtitle` with the saved `request_id` (must be rejected!).
fn build_host_mediated_translator_wasm(server_a_url: &str, server_b_url: &str) -> Vec<u8> {
    let tpl = r#"{"text":"{{subtitle}}"}"#;
    let translated_vtt = "WEBVTT\n\n00:00.000 --> 00:02.000\nTranslated Line\n";
    let empty_ok = r#"{"ok":[]}"#;

    let k_sub_req = r#""subtitle_translate_request""#;
    let k_xfer_done = r#""subtitle_transfer_completed""#;
    let k_status_200 = r#""status":200"#;
    let k_replay = r#""replay_submit""#;
    let k_req_id = r#""request_id":""#;
    let k_src_blob = r#""source_blob":""#;

    let s_ok_open = r#"{"ok":["#;
    let s_exec_1 = r#"{"command":"execute_scoped_subtitle_transfer","request_id":""#;
    let s_exec_2 = r#"","transfer_id":""#;
    let s_exec_3b = format!(
        r#"","endpoint":"{server_b_url}","content_type":"application/json","headers":[],"payload_blob":""#
    );
    let s_exec_3a = format!(
        r#"","endpoint":"{server_a_url}","content_type":"application/json","headers":[],"payload_blob":""#
    );
    let s_exec_4 = r#""}"#;
    let s_comma = ",";
    let s_ok_close = r#"]}"#;

    let s_sub_1 = r#"{"ok":[{"command":"submit_translated_subtitle","request_id":""#;
    let s_sub_2 = r#"","media":"0","generation":{"media":"0","seek":"0","context":"0"},"label":"ZH","lang":"zh-Hans","format":"web_vtt","subtitle_blob":""#;
    let s_sub_3 = r#""}]}"#;
    let sample_exec =
        format!("{s_ok_open}{s_exec_1}1{s_exec_2}2{s_exec_3a}3{s_exec_4}{s_ok_close}");
    let _: iris_api::v2::Reply<iris_api::v2::HostCommand> = serde_json::from_str(&sample_exec)
        .expect("sample ExecuteScopedSubtitleTransfer JSON must match iris-api");
    let sample_sub = format!("{s_sub_1}1{s_sub_2}2{s_sub_3}");
    let _: iris_api::v2::Reply<iris_api::v2::HostCommand> = serde_json::from_str(&sample_sub)
        .expect("sample SubmitTranslatedSubtitle JSON must match iris-api");

    // Pack static strings sequentially starting at offset 1024.
    let mut cursor = 1024usize;
    let mut data_segments = String::new();
    let mut put = |s: &str| -> (usize, usize) {
        let off = cursor;
        let len = s.len();
        data_segments.push_str(&format!(
            "(data (i32.const {off}) \"{}\")\n",
            esc_wat_bytes(s)
        ));
        cursor += len;
        (off, len)
    };

    let (off_tpl, len_tpl) = put(tpl);
    let (off_vtt, len_vtt) = put(translated_vtt);
    let (off_empty, len_empty) = put(empty_ok);
    let (off_k_sub_req, len_k_sub_req) = put(k_sub_req);
    let (off_k_xfer_done, len_k_xfer_done) = put(k_xfer_done);
    let (off_k_status_200, len_k_status_200) = put(k_status_200);
    let (off_k_replay, len_k_replay) = put(k_replay);
    let (off_k_req_id, len_k_req_id) = put(k_req_id);
    let (off_k_src_blob, len_k_src_blob) = put(k_src_blob);

    let (off_ok_open, len_ok_open) = put(s_ok_open);
    let (off_exec_1, len_exec_1) = put(s_exec_1);
    let (off_exec_2, len_exec_2) = put(s_exec_2);
    let (off_exec_3b, len_exec_3b) = put(&s_exec_3b);
    let (off_exec_3a, len_exec_3a) = put(&s_exec_3a);
    let (off_exec_4, len_exec_4) = put(s_exec_4);
    let (off_comma, len_comma) = put(s_comma);
    let (off_ok_close, len_ok_close) = put(s_ok_close);
    let (off_sub_1, len_sub_1) = put(s_sub_1);
    let (off_sub_2, len_sub_2) = put(s_sub_2);
    let (off_sub_3, len_sub_3) = put(s_sub_3);
    assert!(cursor < 8192);

    // Scratch memory layout:
    //  8192..8256: saved request_id ASCII digits
    //  8256..8320: scratch transfer_id ASCII digits
    //  8320..8384: scratch blob_id decimal digits
    // 16384..32768: output JSON buffer
    // 32768..: iris_alloc input buffer
    let wat = format!(
        r#"(module
            (import "iris_v2" "host_blob_new" (func $blob_new (param i32 i32) (result i64)))
            (import "iris_v2" "host_blob_len" (func $blob_len (param i64) (result i64)))
            (memory (export "memory") 4 8)
            {data_segments}
            (global $saved_req_len (mut i32) (i32.const 0))
            (global $out_pos (mut i32) (i32.const 16384))

            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
            (func (export "iris_dealloc") (param i32 i32))

            (func $find (param $hp i32) (param $hl i32) (param $np i32) (param $nl i32) (result i32)
                (local $i i32) (local $j i32) (local $lim i32)
                (if (i32.gt_u (local.get $nl) (local.get $hl)) (then (return (i32.const -1))))
                (local.set $lim (i32.sub (local.get $hl) (local.get $nl)))
                (block $done
                    (loop $outer
                        (br_if $done (i32.gt_u (local.get $i) (local.get $lim)))
                        (local.set $j (i32.const 0))
                        (block $miss
                            (loop $inner
                                (if (i32.eq (local.get $j) (local.get $nl))
                                    (then (return (i32.add (i32.add (local.get $hp) (local.get $i)) (local.get $nl)))))
                                (br_if $miss (i32.ne
                                    (i32.load8_u (i32.add (i32.add (local.get $hp) (local.get $i)) (local.get $j)))
                                    (i32.load8_u (i32.add (local.get $np) (local.get $j)))))
                                (local.set $j (i32.add (local.get $j) (i32.const 1)))
                                (br $inner)))
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $outer)))
                (i32.const -1))

            (func $copy_quoted (param $src i32) (param $end i32) (param $dst i32) (result i32)
                (local $n i32) (local $b i32)
                (block $done
                    (loop $lp
                        (br_if $done (i32.ge_u (i32.add (local.get $src) (local.get $n)) (local.get $end)))
                        (local.set $b (i32.load8_u (i32.add (local.get $src) (local.get $n))))
                        (br_if $done (i32.eq (local.get $b) (i32.const 34)))
                        (i32.store8 (i32.add (local.get $dst) (local.get $n)) (local.get $b))
                        (local.set $n (i32.add (local.get $n) (i32.const 1)))
                        (br $lp)))
                (local.get $n))

            (func $parse_u64 (param $ptr i32) (param $len i32) (result i64)
                (local $i i32) (local $acc i64) (local $d i32)
                (block $done
                    (loop $lp
                        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
                        (local.set $d (i32.sub (i32.load8_u (i32.add (local.get $ptr) (local.get $i))) (i32.const 48)))
                        (local.set $acc (i64.add (i64.mul (local.get $acc) (i64.const 10)) (i64.extend_i32_u (local.get $d))))
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $lp)))
                (local.get $acc))

            (func $fmt_u64 (param $v i64) (param $dst i32) (result i32)
                (local $len i32) (local $i i32) (local $j i32) (local $t i32)
                (if (i64.eqz (local.get $v))
                    (then
                        (i32.store8 (local.get $dst) (i32.const 48))
                        (return (i32.const 1))))
                (block $done
                    (loop $lp
                        (br_if $done (i64.eqz (local.get $v)))
                        (i32.store8
                            (i32.add (local.get $dst) (local.get $len))
                            (i32.add (i32.const 48) (i32.wrap_i64 (i64.rem_u (local.get $v) (i64.const 10)))))
                        (local.set $v (i64.div_u (local.get $v) (i64.const 10)))
                        (local.set $len (i32.add (local.get $len) (i32.const 1)))
                        (br $lp)))
                ;; reverse digits in place
                (local.set $i (i32.const 0))
                (local.set $j (i32.sub (local.get $len) (i32.const 1)))
                (block $rdone
                    (loop $rlp
                        (br_if $rdone (i32.ge_s (local.get $i) (local.get $j)))
                        (local.set $t (i32.load8_u (i32.add (local.get $dst) (local.get $i))))
                        (i32.store8 (i32.add (local.get $dst) (local.get $i))
                            (i32.load8_u (i32.add (local.get $dst) (local.get $j))))
                        (i32.store8 (i32.add (local.get $dst) (local.get $j)) (local.get $t))
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (local.set $j (i32.sub (local.get $j) (i32.const 1)))
                        (br $rlp)))
                (local.get $len))

            (func $append (param $src i32) (param $len i32)
                (local $i i32)
                (block $done
                    (loop $lp
                        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
                        (i32.store8
                            (i32.add (global.get $out_pos) (local.get $i))
                            (i32.load8_u (i32.add (local.get $src) (local.get $i))))
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $lp)))
                (global.set $out_pos (i32.add (global.get $out_pos) (local.get $len))))

            (func $pack_out (result i64)
                (i64.or
                    (i64.shl (i64.const 16384) (i64.const 32))
                    (i64.extend_i32_u (i32.sub (global.get $out_pos) (i32.const 16384)))))

            (func $emit_submit (result i64)
                (local $bid i64) (local $blen i32)
                (local.set $bid (call $blob_new (i32.const {off_vtt}) (i32.const {len_vtt})))
                (if (i64.lt_s (local.get $bid) (i64.const 0)) (then unreachable))
                (local.set $blen (call $fmt_u64 (local.get $bid) (i32.const 8320)))
                (global.set $out_pos (i32.const 16384))
                (call $append (i32.const {off_sub_1}) (i32.const {len_sub_1}))
                (call $append (i32.const 8192) (global.get $saved_req_len))
                (call $append (i32.const {off_sub_2}) (i32.const {len_sub_2}))
                (call $append (i32.const 8320) (local.get $blen))
                (call $append (i32.const {off_sub_3}) (i32.const {len_sub_3}))
                (call $pack_out))

            ;; A reply transfers ownership of each Blob once. Replay the grant,
            ;; never the payload handle, so all three requests reach the broker.
            (func $append_payload
                (local $pid i64)
                (local.set $pid (call $blob_new (i32.const {off_tpl}) (i32.const {len_tpl})))
                (if (i64.lt_s (local.get $pid) (i64.const 0)) (then unreachable))
                (call $append (i32.const 8320) (call $fmt_u64 (local.get $pid) (i32.const 8320))))

            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                (local $pos i32) (local $req_len i32) (local $ref_len i32)
                (local $ref_val i64)
                (local $end i32)
                (local.set $end (i32.add (local.get $ptr) (local.get $len)))

                ;; 1. SubtitleTranslateRequest -> verify opaque ref (not readable blob) + 3 transfer commands
                (if (i32.ge_s (call $find (local.get $ptr) (local.get $len) (i32.const {off_k_sub_req}) (i32.const {len_k_sub_req})) (i32.const 0))
                    (then
                        (local.set $pos (call $find (local.get $ptr) (local.get $len) (i32.const {off_k_req_id}) (i32.const {len_k_req_id})))
                        (local.set $req_len (call $copy_quoted (local.get $pos) (local.get $end) (i32.const 8192)))
                        (global.set $saved_req_len (local.get $req_len))

                        (local.set $pos (call $find (local.get $ptr) (local.get $len) (i32.const {off_k_src_blob}) (i32.const {len_k_src_blob})))
                        (local.set $ref_len (call $copy_quoted (local.get $pos) (local.get $end) (i32.const 8256)))
                        (local.set $ref_val (call $parse_u64 (i32.const 8256) (local.get $ref_len)))
                        ;; HostMediated invariant: source_blob MUST NOT be a guest-readable blob!
                        (if (i64.ge_s (call $blob_len (local.get $ref_val)) (i64.const 0))
                            (then unreachable))

                        (global.set $out_pos (i32.const 16384))
                        (call $append (i32.const {off_ok_open}) (i32.const {len_ok_open}))

                        ;; Cmd 1: unapproved Server B (must be Denied -> 0 hits on B)
                        (call $append (i32.const {off_exec_1}) (i32.const {len_exec_1}))
                        (call $append (i32.const 8192) (local.get $req_len))
                        (call $append (i32.const {off_exec_2}) (i32.const {len_exec_2}))
                        (call $append (i32.const 8256) (local.get $ref_len))
                        (call $append (i32.const {off_exec_3b}) (i32.const {len_exec_3b}))
                        (call $append_payload)
                        (call $append (i32.const {off_exec_4}) (i32.const {len_exec_4}))

                        (call $append (i32.const {off_comma}) (i32.const {len_comma}))

                        ;; Cmd 2: approved Server A (must execute once -> 1 hit on A)
                        (call $append (i32.const {off_exec_1}) (i32.const {len_exec_1}))
                        (call $append (i32.const 8192) (local.get $req_len))
                        (call $append (i32.const {off_exec_2}) (i32.const {len_exec_2}))
                        (call $append (i32.const 8256) (local.get $ref_len))
                        (call $append (i32.const {off_exec_3a}) (i32.const {len_exec_3a}))
                        (call $append_payload)
                        (call $append (i32.const {off_exec_4}) (i32.const {len_exec_4}))

                        (call $append (i32.const {off_comma}) (i32.const {len_comma}))

                        ;; Cmd 3: single-use replay on Server A (must be Denied -> still 1 hit on A)
                        (call $append (i32.const {off_exec_1}) (i32.const {len_exec_1}))
                        (call $append (i32.const 8192) (local.get $req_len))
                        (call $append (i32.const {off_exec_2}) (i32.const {len_exec_2}))
                        (call $append (i32.const 8256) (local.get $ref_len))
                        (call $append (i32.const {off_exec_3a}) (i32.const {len_exec_3a}))
                        (call $append_payload)
                        (call $append (i32.const {off_exec_4}) (i32.const {len_exec_4}))

                        (call $append (i32.const {off_ok_close}) (i32.const {len_ok_close}))
                        (return (call $pack_out))))

                ;; 2. SubtitleTransferCompleted with status 200 -> emit SubmitTranslatedSubtitle
                (if (i32.and
                        (i32.ge_s (call $find (local.get $ptr) (local.get $len) (i32.const {off_k_xfer_done}) (i32.const {len_k_xfer_done})) (i32.const 0))
                        (i32.ge_s (call $find (local.get $ptr) (local.get $len) (i32.const {off_k_status_200}) (i32.const {len_k_status_200})) (i32.const 0)))
                    (then
                        (local.set $pos (call $find (local.get $ptr) (local.get $len) (i32.const {off_k_req_id}) (i32.const {len_k_req_id})))
                        (global.set $saved_req_len (call $copy_quoted (local.get $pos) (local.get $end) (i32.const 8192)))
                        (return (call $emit_submit))))

                ;; 3. Command replay_submit -> re-emit SubmitTranslatedSubtitle with saved request_id
                (if (i32.ge_s (call $find (local.get $ptr) (local.get $len) (i32.const {off_k_replay}) (i32.const {len_k_replay})) (i32.const 0))
                    (then
                        (return (call $emit_submit))))

                (i64.or (i64.shl (i64.const {off_empty}) (i64.const 32)) (i64.const {len_empty})))
        )"#
    );
    wat::parse_str(&wat).expect("valid host-mediated translator WAT")
}

/// Builds a `LocalOnly` WAT translator that verifies `host_blob_len(source_blob) > 0`
/// (plaintext blob IS provided directly to local-only non-networked plugin) and immediately
/// emits `SubmitTranslatedSubtitle`.
fn build_local_only_translator_wasm() -> Vec<u8> {
    let translated_vtt = "WEBVTT\n\n00:00.000 --> 00:02.000\nLocal Translated\n";
    let empty_ok = r#"{"ok":[]}"#;
    let k_sub_req = r#""subtitle_translate_request""#;
    let k_req_id = r#""request_id":""#;
    let k_src_blob = r#""source_blob":""#;
    let s_sub_1 = r#"{"ok":[{"command":"submit_translated_subtitle","request_id":""#;
    let s_sub_2 = r#"","media":"0","generation":{"media":"0","seek":"0","context":"0"},"label":"Local ZH","lang":"zh-Hans","format":"web_vtt","subtitle_blob":""#;
    let s_sub_3 = r#""}]}"#;

    let mut cursor = 1024usize;
    let mut data_segments = String::new();
    let mut put = |s: &str| -> (usize, usize) {
        let off = cursor;
        let len = s.len();
        data_segments.push_str(&format!(
            "(data (i32.const {off}) \"{}\")\n",
            esc_wat_bytes(s)
        ));
        cursor += len;
        (off, len)
    };
    let (off_vtt, len_vtt) = put(translated_vtt);
    let (off_empty, len_empty) = put(empty_ok);
    let (off_k_sub_req, len_k_sub_req) = put(k_sub_req);
    let (off_k_req_id, len_k_req_id) = put(k_req_id);
    let (off_k_src_blob, len_k_src_blob) = put(k_src_blob);
    let (off_sub_1, len_sub_1) = put(s_sub_1);
    let (off_sub_2, len_sub_2) = put(s_sub_2);
    let (off_sub_3, len_sub_3) = put(s_sub_3);

    let wat = format!(
        r#"(module
            (import "iris_v2" "host_blob_new" (func $blob_new (param i32 i32) (result i64)))
            (import "iris_v2" "host_blob_len" (func $blob_len (param i64) (result i64)))
            (memory (export "memory") 4 8)
            {data_segments}
            (global $out_pos (mut i32) (i32.const 16384))
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
            (func (export "iris_dealloc") (param i32 i32))

            (func $find (param $hp i32) (param $hl i32) (param $np i32) (param $nl i32) (result i32)
                (local $i i32) (local $j i32) (local $lim i32)
                (if (i32.gt_u (local.get $nl) (local.get $hl)) (then (return (i32.const -1))))
                (local.set $lim (i32.sub (local.get $hl) (local.get $nl)))
                (block $done
                    (loop $outer
                        (br_if $done (i32.gt_u (local.get $i) (local.get $lim)))
                        (local.set $j (i32.const 0))
                        (block $miss
                            (loop $inner
                                (if (i32.eq (local.get $j) (local.get $nl))
                                    (then (return (i32.add (i32.add (local.get $hp) (local.get $i)) (local.get $nl)))))
                                (br_if $miss (i32.ne
                                    (i32.load8_u (i32.add (i32.add (local.get $hp) (local.get $i)) (local.get $j)))
                                    (i32.load8_u (i32.add (local.get $np) (local.get $j)))))
                                (local.set $j (i32.add (local.get $j) (i32.const 1)))
                                (br $inner)))
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $outer)))
                (i32.const -1))

            (func $copy_quoted (param $src i32) (param $end i32) (param $dst i32) (result i32)
                (local $n i32) (local $b i32)
                (block $done
                    (loop $lp
                        (br_if $done (i32.ge_u (i32.add (local.get $src) (local.get $n)) (local.get $end)))
                        (local.set $b (i32.load8_u (i32.add (local.get $src) (local.get $n))))
                        (br_if $done (i32.eq (local.get $b) (i32.const 34)))
                        (i32.store8 (i32.add (local.get $dst) (local.get $n)) (local.get $b))
                        (local.set $n (i32.add (local.get $n) (i32.const 1)))
                        (br $lp)))
                (local.get $n))

            (func $parse_u64 (param $ptr i32) (param $len i32) (result i64)
                (local $i i32) (local $acc i64) (local $d i32)
                (block $done
                    (loop $lp
                        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
                        (local.set $d (i32.sub (i32.load8_u (i32.add (local.get $ptr) (local.get $i))) (i32.const 48)))
                        (local.set $acc (i64.add (i64.mul (local.get $acc) (i64.const 10)) (i64.extend_i32_u (local.get $d))))
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $lp)))
                (local.get $acc))

            (func $fmt_u64 (param $v i64) (param $dst i32) (result i32)
                (local $len i32) (local $i i32) (local $j i32) (local $t i32)
                (if (i64.eqz (local.get $v))
                    (then (i32.store8 (local.get $dst) (i32.const 48)) (return (i32.const 1))))
                (block $done
                    (loop $lp
                        (br_if $done (i64.eqz (local.get $v)))
                        (i32.store8 (i32.add (local.get $dst) (local.get $len))
                            (i32.add (i32.const 48) (i32.wrap_i64 (i64.rem_u (local.get $v) (i64.const 10)))))
                        (local.set $v (i64.div_u (local.get $v) (i64.const 10)))
                        (local.set $len (i32.add (local.get $len) (i32.const 1)))
                        (br $lp)))
                (local.set $i (i32.const 0))
                (local.set $j (i32.sub (local.get $len) (i32.const 1)))
                (block $rdone
                    (loop $rlp
                        (br_if $rdone (i32.ge_s (local.get $i) (local.get $j)))
                        (local.set $t (i32.load8_u (i32.add (local.get $dst) (local.get $i))))
                        (i32.store8 (i32.add (local.get $dst) (local.get $i))
                            (i32.load8_u (i32.add (local.get $dst) (local.get $j))))
                        (i32.store8 (i32.add (local.get $dst) (local.get $j)) (local.get $t))
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (local.set $j (i32.sub (local.get $j) (i32.const 1)))
                        (br $rlp)))
                (local.get $len))

            (func $append (param $src i32) (param $len i32)
                (local $i i32)
                (block $done
                    (loop $lp
                        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
                        (i32.store8 (i32.add (global.get $out_pos) (local.get $i))
                            (i32.load8_u (i32.add (local.get $src) (local.get $i))))
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $lp)))
                (global.set $out_pos (i32.add (global.get $out_pos) (local.get $len))))

            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                (local $pos i32) (local $req_len i32) (local $src_len i32) (local $bid i64) (local $blen i32)
                (local $end i32)
                (local.set $end (i32.add (local.get $ptr) (local.get $len)))
                (if (i32.ge_s (call $find (local.get $ptr) (local.get $len) (i32.const {off_k_sub_req}) (i32.const {len_k_sub_req})) (i32.const 0))
                    (then
                        (local.set $pos (call $find (local.get $ptr) (local.get $len) (i32.const {off_k_req_id}) (i32.const {len_k_req_id})))
                        (local.set $req_len (call $copy_quoted (local.get $pos) (local.get $end) (i32.const 8192)))
                        (local.set $pos (call $find (local.get $ptr) (local.get $len) (i32.const {off_k_src_blob}) (i32.const {len_k_src_blob})))
                        (local.set $src_len (call $copy_quoted (local.get $pos) (local.get $end) (i32.const 8256)))
                        ;; LocalOnly invariant: guest receives readable plaintext blob (> 0 bytes).
                        (if (i64.le_s (call $blob_len (call $parse_u64 (i32.const 8256) (local.get $src_len))) (i64.const 0))
                            (then unreachable))
                        (local.set $bid (call $blob_new (i32.const {off_vtt}) (i32.const {len_vtt})))
                        (local.set $blen (call $fmt_u64 (local.get $bid) (i32.const 8320)))
                        (global.set $out_pos (i32.const 16384))
                        (call $append (i32.const {off_sub_1}) (i32.const {len_sub_1}))
                        (call $append (i32.const 8192) (local.get $req_len))
                        (call $append (i32.const {off_sub_2}) (i32.const {len_sub_2}))
                        (call $append (i32.const 8320) (local.get $blen))
                        (call $append (i32.const {off_sub_3}) (i32.const {len_sub_3}))
                        (return (i64.or (i64.shl (i64.const 16384) (i64.const 32))
                            (i64.extend_i32_u (i32.sub (global.get $out_pos) (i32.const 16384)))))))
                (i64.or (i64.shl (i64.const {off_empty}) (i64.const 32)) (i64.const {len_empty})))
        )"#
    );
    wat::parse_str(&wat).expect("valid local-only translator WAT")
}

#[test]
fn subtitle_transfer_exfiltration_firewall_and_local_only_delivery() {
    // 1. Networked plugin attempting to hold SubtitleTranslate is blocked by firewall.
    let registry = SubtitleTransferRegistry::default();
    let ledger = Ledger::default();
    let spec = SubtitleTransferSpec {
        mode: SubtitleTransferMode::LocalOnly,
        endpoints: Vec::new(),
        max_payload_bytes: None,
        disclosure: None,
    };
    let bad_grants = BTreeSet::from([Capability::SubtitleTranslate, Capability::NetHttp]);
    let res = registry.begin(
        BeginSubtitleTranslationParams {
            plugin_id: "vendor.evil".into(),
            session_id: Id(1),
            media_id: Id(0),
            generation: Generation::default(),
            track_id: 1,
            track_revision: 1,
            source_lang: Some("en".into()),
            target_lang: "zh-Hans".into(),
            format: SubtitleFormat::WebVtt,
            source_text: "WEBVTT\n\n00:00.000 --> 00:01.000\nSecret\n".into(),
            approved_destination: None,
            workbench_instance_id: None,
        },
        crate::subtitle_transfer::SubtitlePluginIdentity {
            installation_id: "inst-evil".into(),
            content_digest: [1u8; 32],
            grants: &bad_grants,
            transfer_spec: Some(&spec),
        },
        &ledger,
        None,
    );
    assert!(matches!(res, Err(ErrorCode::Denied)));

    // 2. End-to-end LocalOnly translation produces 1 independent translated subtitle attachment.
    let dir = TestDir::new("local-only");
    let mut installer = Installer::new(
        dir.0.join("plugins-v2"),
        dir.0.join("plugin-v2-state"),
        Ledger::default(),
    );
    let manifest = serde_json::json!({
        "id": "vendor.local_tr",
        "name": "Local Translator",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["subtitle_translate"],
        "subtitle_transfer": { "mode": "local_only", "endpoints": [] },
    });
    let archive = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", &build_local_only_translator_wasm()),
    ]);
    let pkg = Package::from_zip(&archive, Provenance::User).unwrap();
    let subtitle_transfer = crate::url_resolver::canonicalize_optional_subtitle_transfer(
        pkg.manifest.subtitle_transfer.as_ref(),
    )
    .unwrap();
    installer
        .install(
            &archive,
            Approval {
                digest: pkg.digest,
                local_files: vec![],
                grants: pkg.manifest.permissions.into_iter().collect(),
                network: pkg.manifest.network,
                subtitle_transfer,
                previous: None,
            },
        )
        .unwrap();

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    wait(|| {
        ws.poll();
        ws.subtitle_translators()
            .iter()
            .any(|(pid, _, _)| *pid == "vendor.local_tr")
    });

    ws.set_subtitle_track_revision(7, 1);
    let _grant = ws
        .begin_subtitle_translation(BeginSubtitleTranslationParams {
            plugin_id: "vendor.local_tr".into(),
            session_id: Id(0),
            media_id: Id(0),
            generation: ws.generation(),
            track_id: 7,
            track_revision: 1,
            source_lang: Some("en".into()),
            target_lang: "zh-Hans".into(),
            format: SubtitleFormat::WebVtt,
            source_text: "WEBVTT\n\n00:00.000 --> 00:02.000\nLocal Source\n".into(),
            approved_destination: None,
            workbench_instance_id: None,
        })
        .unwrap();

    let mut req = None;
    wait(|| {
        for act in ws.poll().actions {
            if let ActionKind::Enhancement(r) = act.kind {
                req = Some(r);
            }
        }
        req.is_some()
    });
    assert!(matches!(
        ws.execute_enhancement(req.unwrap(), true, 0, || {
            Err(iris_core::store::AnnotationError::Denied)
        }),
        EnhancementOutcome::Queued
    ));
    let mut attached = None;
    wait(|| {
        for eff in ws.poll().effects {
            if let ReadyEffect::Attachment(att) = eff {
                attached = Some(att.into_external_track());
            }
        }
        attached.is_some()
    });
    let track = attached.unwrap();
    assert!(!track.is_audio());
    assert_eq!(track.lang(), Some("zh-Hans"));
    drop(track);

    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}

#[test]
fn subtitle_transfer_host_mediated_loopback_pinning_seek_tolerance_and_all_revocations() {
    let secret_line = "SECRET_SUBTITLE_LINE_42";
    let source_vtt = format!("WEBVTT\n\n00:00.000 --> 00:02.000\n{secret_line}\n");

    let server_a = LoopbackServer::start(true);
    let server_b = LoopbackServer::start(false);
    let url_a = "https://translate-a.example.com/translate".to_owned();
    let url_b = "https://translate-b.example.com/translate".to_owned();

    let dir = TestDir::new("host-mediated");
    let mut installer = Installer::new(
        dir.0.join("plugins-v2"),
        dir.0.join("plugin-v2-state"),
        Ledger::default(),
    );
    let manifest = serde_json::json!({
        "id": "vendor.remote_tr",
        "name": "Remote Translator",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["subtitle_translate"],
        "commands": [{"id": "replay_submit", "title": "Replay"}],
        "subtitle_transfer": {
            "mode": "host_mediated",
            "endpoints": [url_a],
            "max_payload_bytes": 65536
        },
    });
    let archive = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
        (
            "plugin.wasm",
            &build_host_mediated_translator_wasm(&url_a, &url_b),
        ),
    ]);
    let pkg = Package::from_zip(&archive, Provenance::User).unwrap();
    let subtitle_transfer = crate::url_resolver::canonicalize_optional_subtitle_transfer(
        pkg.manifest.subtitle_transfer.as_ref(),
    )
    .unwrap();
    let installed = installer
        .install(
            &archive,
            Approval {
                digest: pkg.digest,
                local_files: vec![],
                grants: pkg.manifest.permissions.into_iter().collect(),
                network: pkg.manifest.network,
                subtitle_transfer,
                previous: None,
            },
        )
        .unwrap();

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    ws.set_test_subtitle_loopback_target(&url_a, server_a.port);
    ws.set_test_subtitle_loopback_target(&url_b, server_b.port);
    wait(|| {
        ws.poll();
        ws.subtitle_translators()
            .iter()
            .any(|(pid, _, _)| *pid == "vendor.remote_tr")
    });

    ws.set_subtitle_track_revision(3, 4);
    // A stale confirmation cannot replace the host's live bindings or register
    // an unknown workbench. Only the following freshly approved request may run.
    let valid = BeginSubtitleTranslationParams {
        plugin_id: "vendor.remote_tr".into(),
        session_id: Id(0),
        media_id: Id(0),
        generation: ws.generation(),
        track_id: 3,
        track_revision: 4,
        source_lang: Some("en".into()),
        target_lang: "zh-Hans".into(),
        format: SubtitleFormat::WebVtt,
        source_text: source_vtt.clone(),
        approved_destination: Some(url_a.clone()),
        workbench_instance_id: None,
    };
    let mut stale_generation = valid.generation;
    stale_generation.media = Id(42);
    for invalid in [
        BeginSubtitleTranslationParams {
            generation: stale_generation,
            ..valid.clone()
        },
        BeginSubtitleTranslationParams {
            media_id: Id(42),
            ..valid.clone()
        },
        BeginSubtitleTranslationParams {
            session_id: Id(u64::MAX),
            ..valid.clone()
        },
        BeginSubtitleTranslationParams {
            track_revision: 3,
            ..valid.clone()
        },
        BeginSubtitleTranslationParams {
            track_id: 55,
            ..valid.clone()
        },
        BeginSubtitleTranslationParams {
            workbench_instance_id: Some(Id(u64::MAX)),
            ..valid.clone()
        },
        BeginSubtitleTranslationParams {
            approved_destination: Some(url_b.clone()),
            ..valid.clone()
        },
    ] {
        assert_eq!(
            ws.begin_subtitle_translation(invalid).err(),
            Some(ErrorCode::Denied)
        );
    }
    assert_eq!(server_a.hits(), 0);
    assert_eq!(server_b.hits(), 0);

    // Scenario 1: Server A gets 1 POST with substituted plaintext, Server B gets 0,
    // ordinary seek succeeds and attaches ONCE, replay produces 0 attachments, zero plaintext in logs.
    let wb_ok = ws.open_workbench_instance().unwrap();
    let _grant1 = ws
        .begin_subtitle_translation(BeginSubtitleTranslationParams {
            workbench_instance_id: Some(wb_ok),
            ..valid
        })
        .unwrap();

    wait(|| {
        ws.poll();
        server_a.hits() == 1
    });
    assert_eq!(
        server_b.hits(),
        0,
        "unapproved Server B must receive 0 requests"
    );
    assert!(
        server_a.bodies()[0].contains(secret_line),
        "Server A must receive host-substituted subtitle plaintext"
    );

    // Perform an ordinary seek while translation is in flight -> MUST NOT invalidate!
    ws.advance_seek().unwrap();
    server_a.release_responses();

    let mut submit_req = None;
    wait(|| {
        for act in ws.poll().actions {
            if let ActionKind::Enhancement(r) = act.kind {
                submit_req = Some(r);
            }
        }
        submit_req.is_some()
    });
    assert_eq!(
        server_a.hits(),
        1,
        "single-use transfer replay must NOT hit Server A a second time"
    );
    assert_eq!(server_b.hits(), 0);
    assert!(matches!(
        ws.execute_enhancement(submit_req.unwrap(), true, 0, || {
            Err(iris_core::store::AnnotationError::Denied)
        }),
        EnhancementOutcome::Queued
    ));
    let mut attached = None;
    wait(|| {
        for eff in ws.poll().effects {
            if let ReadyEffect::Attachment(att) = eff {
                attached = Some(att.into_external_track());
            }
        }
        attached.is_some()
    });
    drop(attached.unwrap());

    // Replay SubmitTranslatedSubtitle -> MUST be rejected with Denied (0 additional attachments).
    let _ = ws.send_user_event(
        "vendor.remote_tr",
        HostEvent::Command {
            id: "replay_submit".into(),
            snapshot: None,
        },
    );
    let mut replay_req = None;
    wait(|| {
        for act in ws.poll().actions {
            if let ActionKind::Enhancement(r) = act.kind {
                replay_req = Some(r);
            }
        }
        replay_req.is_some()
    });
    assert!(matches!(
        ws.execute_enhancement(replay_req.unwrap(), true, 0, || {
            Err(iris_core::store::AnnotationError::Denied)
        }),
        EnhancementOutcome::Rejected {
            code: ErrorCode::Denied,
            ..
        }
    ));

    // Scenario 2: Track revision 4 -> 5 invalidates submission (0 attachments).
    ws.set_subtitle_track_revision(9, 4);
    let _grant_rev = ws
        .begin_subtitle_translation(BeginSubtitleTranslationParams {
            plugin_id: "vendor.remote_tr".into(),
            session_id: Id(0),
            media_id: Id(0),
            generation: ws.generation(),
            track_id: 9,
            track_revision: 4,
            source_lang: Some("en".into()),
            target_lang: "zh-Hans".into(),
            format: SubtitleFormat::WebVtt,
            source_text: source_vtt.clone(),
            approved_destination: Some(url_a.clone()),
            workbench_instance_id: Some(wb_ok),
        })
        .unwrap();
    let mut rev_req = None;
    wait(|| {
        for act in ws.poll().actions {
            if let ActionKind::Enhancement(r) = act.kind {
                rev_req = Some(r);
            }
        }
        rev_req.is_some()
    });
    ws.set_subtitle_track_revision(9, 5);
    assert!(matches!(
        ws.execute_enhancement(rev_req.unwrap(), true, 0, || {
            Err(iris_core::store::AnnotationError::Denied)
        }),
        EnhancementOutcome::Rejected {
            code: ErrorCode::Denied,
            ..
        }
    ));

    // Scenario 3: Explicit grant revocation -> 0 attachments.
    ws.set_subtitle_track_revision(10, 1);
    let grant_revoke = ws
        .begin_subtitle_translation(BeginSubtitleTranslationParams {
            plugin_id: "vendor.remote_tr".into(),
            session_id: Id(0),
            media_id: Id(0),
            generation: ws.generation(),
            track_id: 10,
            track_revision: 1,
            source_lang: Some("en".into()),
            target_lang: "zh-Hans".into(),
            format: SubtitleFormat::WebVtt,
            source_text: source_vtt.clone(),
            approved_destination: Some(url_a.clone()),
            workbench_instance_id: Some(wb_ok),
        })
        .unwrap();
    let mut revoke_req = None;
    wait(|| {
        for act in ws.poll().actions {
            if let ActionKind::Enhancement(r) = act.kind {
                revoke_req = Some(r);
            }
        }
        revoke_req.is_some()
    });
    assert!(ws.revoke_subtitle_translation(grant_revoke.grant_id));
    assert!(matches!(
        ws.execute_enhancement(revoke_req.unwrap(), true, 0, || {
            Err(iris_core::store::AnnotationError::Denied)
        }),
        EnhancementOutcome::Rejected {
            code: ErrorCode::Denied,
            ..
        }
    ));

    // Scenario 4: Workbench closure -> 0 attachments.
    let wb_closing = ws.open_workbench_instance().unwrap();
    ws.set_subtitle_track_revision(11, 1);
    let _grant_wb = ws
        .begin_subtitle_translation(BeginSubtitleTranslationParams {
            plugin_id: "vendor.remote_tr".into(),
            session_id: Id(0),
            media_id: Id(0),
            generation: ws.generation(),
            track_id: 11,
            track_revision: 1,
            source_lang: Some("en".into()),
            target_lang: "zh-Hans".into(),
            format: SubtitleFormat::WebVtt,
            source_text: source_vtt.clone(),
            approved_destination: Some(url_a.clone()),
            workbench_instance_id: Some(wb_closing),
        })
        .unwrap();
    let mut wb_req = None;
    wait(|| {
        for act in ws.poll().actions {
            if let ActionKind::Enhancement(r) = act.kind {
                wb_req = Some(r);
            }
        }
        wb_req.is_some()
    });
    ws.close_workbench_instance(wb_closing);
    assert!(matches!(
        ws.execute_enhancement(wb_req.unwrap(), true, 0, || {
            Err(iris_core::store::AnnotationError::Denied)
        }),
        EnhancementOutcome::Rejected {
            code: ErrorCode::Denied,
            ..
        }
    ));

    // Scenario 5: Media change -> 0 attachments.
    ws.set_subtitle_track_revision(12, 1);
    let _grant_media = ws
        .begin_subtitle_translation(BeginSubtitleTranslationParams {
            plugin_id: "vendor.remote_tr".into(),
            session_id: Id(0),
            media_id: Id(0),
            generation: ws.generation(),
            track_id: 12,
            track_revision: 1,
            source_lang: Some("en".into()),
            target_lang: "zh-Hans".into(),
            format: SubtitleFormat::WebVtt,
            source_text: source_vtt.clone(),
            approved_destination: Some(url_a.clone()),
            workbench_instance_id: Some(wb_ok),
        })
        .unwrap();
    let mut media_req = None;
    wait(|| {
        for act in ws.poll().actions {
            if let ActionKind::Enhancement(r) = act.kind {
                media_req = Some(r);
            }
        }
        media_req.is_some()
    });
    ws.advance_media().unwrap();
    assert!(matches!(
        ws.execute_enhancement(media_req.unwrap(), true, 0, || {
            Err(iris_core::store::AnnotationError::Denied)
        }),
        EnhancementOutcome::Rejected { .. }
    ));

    // Scenario 6: Content digest mismatch (upgrade) -> Denied (0 attachments).
    let reg = SubtitleTransferRegistry::default();
    let ledger = Ledger::default();
    let spec = SubtitleTransferSpec {
        mode: SubtitleTransferMode::LocalOnly,
        endpoints: Vec::new(),
        max_payload_bytes: None,
        disclosure: None,
    };
    let grants = BTreeSet::from([Capability::SubtitleTranslate]);
    let issued = reg
        .begin(
            BeginSubtitleTranslationParams {
                plugin_id: "vendor.remote_tr".into(),
                session_id: Id(1),
                media_id: Id(0),
                generation: Generation::default(),
                track_id: 1,
                track_revision: 1,
                source_lang: Some("en".into()),
                target_lang: "zh-Hans".into(),
                format: SubtitleFormat::WebVtt,
                source_text: source_vtt,
                approved_destination: None,
                workbench_instance_id: None,
            },
            crate::subtitle_transfer::SubtitlePluginIdentity {
                installation_id: installed.installation_id.clone(),
                content_digest: installed.digest,
                grants: &grants,
                transfer_spec: Some(&spec),
            },
            &ledger,
            None,
        )
        .unwrap();
    let mut wrong_digest = installed.digest;
    wrong_digest[0] ^= 0xff;
    let submit_res = reg.verify_and_consume_submission(
        crate::subtitle_transfer::SubtitleSubmission {
            plugin_id: "vendor.remote_tr",
            request_id: issued.grant.request_id,
            media: Id(0),
            generation: Generation::default(),
            format: SubtitleFormat::WebVtt,
            subtitle_bytes: b"WEBVTT\n\n00:00.000 --> 00:01.000\nAlt\n",
        },
        &SubtitleBindingContext {
            session_id: Id(1),
            media_id: Id(0),
            media_generation: Id(0),
            track_id: 1,
            track_revision: 1,
            installation_id: installed.installation_id,
            content_digest: wrong_digest,
            workbench_alive: true,
        },
        None,
    );
    assert_eq!(submit_res.err(), Some(ErrorCode::Denied));

    // Zero subtitle plaintext leaked into diagnostics!
    let diag_report = ws.format_plugin_diagnostics("vendor.remote_tr");
    assert!(
        !diag_report.contains(secret_line),
        "subtitle plaintext must NEVER appear in diagnostics: {diag_report}"
    );

    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}
