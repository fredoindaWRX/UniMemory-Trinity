//! A page on this PC that shows the three layers, what they say to each
//! other and what was decided. Read-only.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

use crate::bus::Bus;

const PAGE: &str = include_str!("panel.html");

pub fn serve(bus: Bus, port: u16) -> std::io::Result<()> {
    // This PC only.
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut first = String::new();
            if BufReader::new(&stream).read_line(&mut first).is_err() {
                continue;
            }
            let (kind, body) = if first.starts_with("GET /state") {
                ("application/json", bus.snapshot().to_string())
            } else {
                ("text/html; charset=utf-8", PAGE.to_owned())
            };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    Ok(())
}
