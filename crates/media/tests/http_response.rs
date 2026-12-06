use std::io;
use tokio::{io::AsyncReadExt, net::TcpStream};

pub async fn read_response(
    stream: &mut TcpStream,
    head_only: bool,
) -> io::Result<(String, Vec<u8>, Vec<u8>)> {
    let mut response = Vec::new();
    while !response.windows(4).any(|window| window == b"\r\n\r\n") {
        let mut buffer = [0; 4096];
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "headers ended",
            ));
        }
        response.extend_from_slice(&buffer[..count]);
    }
    let at = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap();
    let head = String::from_utf8(response[..at].to_vec())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut body = response[at + 4..].to_vec();
    let length = if head_only {
        0
    } else {
        head.lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length: ")
                    .and_then(|value| value.parse::<usize>().ok())
            })
            .unwrap_or(0)
    };
    while body.len() < length {
        let mut buffer = vec![0; (length - body.len()).min(64 * 1024)];
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "body ended"));
        }
        body.extend_from_slice(&buffer[..count]);
    }
    let surplus = body.split_off(length);
    Ok((head, body, surplus))
}
