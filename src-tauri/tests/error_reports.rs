//! One test in its own process: the reporter is shared by the whole program

use intelligent_dam_lib::test_support::{configure_error_reports, Database};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

/// Everything that arrives within `wait`
fn received(server: &TcpListener, wait: Duration) -> Vec<String> {
    let (mut requests, start) = (Vec::new(), Instant::now());
    while start.elapsed() < wait {
        let Ok((mut stream, _)) = server.accept() else {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let (mut bytes, mut buffer) = (Vec::new(), [0; 4096]);
        while let Ok(n @ 1..) = stream.read(&mut buffer) {
            bytes.extend_from_slice(&buffer[..n]);
        }
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        requests.push(String::from_utf8(bytes).unwrap());
    }
    requests
}

#[test]
fn nothing_leaves_until_it_is_turned_on_and_then_no_private_text() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let dsn = format!("http://key@{}/7", server.local_addr().unwrap());
    let db = Database::new(":memory:").unwrap();
    let fail = |message: &str| {
        let path = Some("/影片/Secret Title.mp4");
        db.insert_error_log("move", None, path, message, Some("Secret detail")).unwrap();
    };
    let quiet = Duration::from_millis(800);

    fail("before it is turned on");
    configure_error_reports(None);
    fail("turned off");
    assert_eq!(received(&server, quiet), Vec::<String>::new());

    configure_error_reports(Some(&dsn));
    fail("move failed: /影片/Secret Title.mp4 (os error 5)");
    fail("move failed: /影片/Secret Other.mp4 (os error 5)");
    db.insert_error_log_with_level("move", None, None, "only a warning", None, "warn").unwrap();
    let sent = received(&server, Duration::from_secs(2));
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with("POST /api/7/envelope/ HTTP/1.1"), "{}", sent[0]);
    assert!(sent[0].contains(r#""formatted":"move failed (os error 5)""#), "{}", sent[0]);
    for private in ["Secret", "影片", "mp4"] {
        assert!(!sent[0].contains(private), "{private} in {}", sent[0]);
    }

    configure_error_reports(None);
    fail("another problem");
    assert_eq!(received(&server, quiet), Vec::<String>::new());
}
