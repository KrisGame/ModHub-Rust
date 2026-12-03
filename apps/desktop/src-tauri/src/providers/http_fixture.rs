use reqwest::Url;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub(super) type Reply = (u16, &'static str, String, Duration);

pub(super) fn reply(status: u16, headers: &'static str, body: impl Into<String>) -> Reply {
    (status, headers, body.into(), Duration::ZERO)
}

pub(super) fn server(replies: Vec<Reply>, prefix: &str) -> (Url, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = Url::parse(&format!(
        "http://{}/{prefix}",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let traffic = Arc::new(Mutex::new(Vec::new()));
    let trace = traffic.clone();
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        for (status, headers, body, delay) in replies {
            let (mut socket, mut request, payload) = loop {
                if std::time::Instant::now() >= deadline {
                    return;
                }
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        socket.set_nodelay(true).unwrap();
                        socket
                            .set_read_timeout(Some(Duration::from_secs(1)))
                            .unwrap();
                        let mut buffered = BufReader::new(&mut socket);
                        let mut request = String::new();
                        let complete = loop {
                            let mut line = String::new();
                            match buffered.read_line(&mut line) {
                                Ok(0) | Err(_) => break false,
                                Ok(_) if line == "\r\n" => break true,
                                Ok(_) => request.push_str(&line),
                            }
                        };
                        if !complete || request.is_empty() {
                            continue;
                        }
                        let length = request
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if !name.eq_ignore_ascii_case("content-length") {
                                    return None;
                                }
                                value.trim().parse::<usize>().ok()
                            })
                            .unwrap_or(0);
                        let mut payload = vec![0; length];
                        if buffered.read_exact(&mut payload).is_ok() {
                            break (socket, request, payload);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(4))
                    }
                    _ => return,
                }
            };
            request.push_str(&String::from_utf8_lossy(&payload));
            trace.lock().unwrap().push(request);
            let mut response = format!(
                "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
                body.len()
            );
            if delay.is_zero() {
                response.push_str(&body);
                let _ = socket.write_all(response.as_bytes());
                let _ = socket.shutdown(Shutdown::Write);
            } else if socket.write_all(response.as_bytes()).is_ok() {
                thread::spawn(move || {
                    thread::sleep(delay);
                    let _ = socket.write_all(body.as_bytes());
                    let _ = socket.shutdown(Shutdown::Write);
                });
            }
        }
    });
    (base, traffic)
}

#[test]
fn incomplete_connection_does_not_consume_a_reply() {
    use std::net::TcpStream;
    let (base, traffic) = server(vec![reply(200, "", "42")], "v2");
    let address = base.socket_addrs(|| None).unwrap()[0];
    let mut abandoned = TcpStream::connect(address).unwrap();
    abandoned.write_all(b"GET /abandoned").unwrap();
    drop(abandoned);

    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
        .write_all(b"GET /v2/test HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.ends_with("\r\n\r\n42"));
    assert_eq!(traffic.lock().unwrap().len(), 1);
}
