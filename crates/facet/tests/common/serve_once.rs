//! One-shot loopback HTTP mock server.

use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    thread::{self, JoinHandle},
};

pub(crate) fn serve_once(
    body: Vec<u8>,
    content_type: &str,
) -> io::Result<(String, JoinHandle<Vec<u8>>)> {
    serve_once_at("127.0.0.1:0", body, content_type)
}

/// Serves one request on `bind`, answering with `body` and returning the
/// request body through the join handle.
pub(crate) fn serve_once_at(
    bind: &str,
    body: Vec<u8>,
    content_type: &str,
) -> io::Result<(String, JoinHandle<Vec<u8>>)> {
    let listener = TcpListener::bind(bind)?;
    let address = listener.local_addr()?;
    let content_type = content_type.to_owned();
    let handle = thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return Vec::new();
        };
        let request = read_request(&mut stream).unwrap_or_default();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        drop(stream.write_all(response.as_bytes()));
        drop(stream.write_all(&body));
        request
    });
    Ok((format!("http://{address}"), handle))
}

fn read_request(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 8 * 1024];
    let header_end = read_header_end(stream, &mut request, &mut buffer)?;
    let head = String::from_utf8_lossy(request.get(..header_end).unwrap_or_default()).into_owned();
    let content_length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(Some(0))
        .unwrap_or(0);
    while request.len().saturating_sub(header_end) < content_length {
        read_chunk(stream, &mut request, &mut buffer)?;
    }
    let end = header_end
        .checked_add(content_length)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "body length overflow"))?;
    Ok(request.get(header_end..end).unwrap_or_default().to_vec())
}

fn read_header_end(
    stream: &mut TcpStream,
    request: &mut Vec<u8>,
    buffer: &mut [u8; 8 * 1024],
) -> io::Result<usize> {
    loop {
        if let Some(position) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            return Ok(position + 4);
        }
        read_chunk(stream, request, buffer)?;
    }
}

fn read_chunk(
    stream: &mut TcpStream,
    request: &mut Vec<u8>,
    buffer: &mut [u8; 8 * 1024],
) -> io::Result<()> {
    let count = stream.read(buffer)?;
    if count == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "connection closed before request complete",
        ));
    }
    let chunk = buffer
        .get(..count)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "read larger than buffer"))?;
    request.extend_from_slice(chunk);
    Ok(())
}
