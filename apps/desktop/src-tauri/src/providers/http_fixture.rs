use reqwest::Url;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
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
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(4))
                    }
                    _ => return,
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut buffered = BufReader::new(&mut socket);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                if buffered.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line);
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
            if buffered.read_exact(&mut payload).is_err() {
                return;
            }
            request.push_str(&String::from_utf8_lossy(&payload));
            trace.lock().unwrap().push(request);
            let _ = write!(
                socket,
                "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
                body.len()
            );
            thread::spawn(move || {
                thread::sleep(delay);
                let _ = socket.write_all(body.as_bytes());
            });
        }
    });
    (base, traffic)
}
