//! Loopback one-shot HTTP server for request integration tests.

use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    thread::{self, JoinHandle},
};

#[derive(Debug)]
pub(crate) struct CapturedRequest {
    pub(crate) head: String,
    pub(crate) body: Vec<u8>,
}

pub(crate) fn serve_once(
    body: Vec<u8>,
    content_type: &str,
) -> io::Result<(String, JoinHandle<io::Result<CapturedRequest>>)> {
    serve_response("200 OK", String::new(), body, content_type)
}

pub(crate) fn serve_redirect(
    location: &str,
) -> io::Result<(String, JoinHandle<io::Result<CapturedRequest>>)> {
    serve_response(
        "302 Found",
        format!("Location: {location}\r\n"),
        Vec::new(),
        "text/plain",
    )
}

fn serve_response(
    status: &'static str,
    extra_headers: String,
    body: Vec<u8>,
    content_type: &str,
) -> io::Result<(String, JoinHandle<io::Result<CapturedRequest>>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let content_type = content_type.to_owned();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept()?;
        handle_connection(stream, status, &extra_headers, &body, &content_type)
    });
    Ok((format!("http://{address}"), handle))
}

fn handle_connection(
    mut stream: TcpStream,
    status: &str,
    extra_headers: &str,
    body: &[u8],
    content_type: &str,
) -> io::Result<CapturedRequest> {
    let (head, request_body) = read_request(&mut stream)?;
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.write_all(body)?;
    Ok(CapturedRequest {
        head,
        body: request_body,
    })
}

fn read_request(stream: &mut TcpStream) -> io::Result<(String, Vec<u8>)> {
    let mut head_bytes = Vec::new();
    loop {
        let mut byte = [0_u8; 1];
        stream.read_exact(&mut byte)?;
        head_bytes.extend_from_slice(&byte);
        if head_bytes.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&head_bytes).into_owned();
    let content_length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let chunked = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .any(|(name, value)| {
            name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        });
    let body = if chunked {
        read_chunked_body(stream)?
    } else {
        let mut body = vec![0_u8; content_length];
        stream.read_exact(&mut body)?;
        body
    };
    Ok((head, body))
}

fn read_chunked_body(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let line = read_line(stream)?;
        let size_text = String::from_utf8_lossy(&line);
        let size = usize::from_str_radix(size_text.trim(), 16)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if size == 0 {
            loop {
                let trailer = read_line(stream)?;
                if trailer == b"\r\n" || trailer.is_empty() {
                    break;
                }
            }
            break;
        }
        let mut chunk = vec![0_u8; size.saturating_add(2)];
        stream.read_exact(&mut chunk)?;
        if let Some(data) = chunk.get(..size) {
            body.extend_from_slice(data);
        }
    }
    Ok(body)
}

fn read_line(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let mut byte = [0_u8; 1];
        stream.read_exact(&mut byte)?;
        line.extend_from_slice(&byte);
        if line.ends_with(b"\r\n") {
            break;
        }
    }
    Ok(line)
}
