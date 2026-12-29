use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MAX_SIZE: usize = 4096;
const OVERHEAD: usize = 10;
const MAX_CONNECTIONS: usize = 5;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const IO_POLL: Duration = Duration::from_millis(100);

pub(crate) struct Request {
    pub line: String,
    pub response: mpsc::Sender<String>,
}

pub(crate) struct Listener {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Listener {
    pub(crate) fn start(
        address: SocketAddr,
        password: String,
    ) -> io::Result<(Self, mpsc::Receiver<Request>)> {
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        let (commands, requests) = mpsc::sync_channel(MAX_CONNECTIONS);
        let password: Arc<[u8]> = password.into_bytes().into();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::Builder::new()
            .name("rcon-listener".to_owned())
            .spawn(move || {
                let mut workers: Vec<JoinHandle<()>> = Vec::new();
                while !flag.load(Ordering::Acquire) {
                    workers.retain(|worker| !worker.is_finished());
                    match listener.accept() {
                        Ok((stream, _)) if workers.len() < MAX_CONNECTIONS => {
                            let worker_stop = flag.clone();
                            let worker_password = password.clone();
                            let worker_commands = commands.clone();
                            if let Ok(worker) = thread::Builder::new()
                                .name("rcon-client".to_owned())
                                .spawn(move || {
                                    let _ = handle(
                                        stream,
                                        &worker_password,
                                        &worker_commands,
                                        &worker_stop,
                                    );
                                })
                            {
                                workers.push(worker);
                            }
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(IO_POLL)
                        }
                        Err(error) => {
                            eprintln!("necrod: RCON listener: {error}");
                            break;
                        }
                    }
                }
                flag.store(true, Ordering::Release);
                for worker in workers {
                    let _ = worker.join();
                }
            })?;
        Ok((
            Self {
                stop,
                thread: Some(thread),
            },
            requests,
        ))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Frame {
    id: i32,
    kind: i32,
    body: Vec<u8>,
}

impl Frame {
    fn read(stream: &mut TcpStream, stop: &AtomicBool) -> io::Result<Self> {
        let mut header = [0; 4];
        read_exact(stream, stop, &mut header)?;
        let size = i32::from_le_bytes(header) as usize;
        if !(OVERHEAD..=MAX_SIZE).contains(&size) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid RCON record size",
            ));
        }
        let mut bytes = vec![0; size];
        read_exact(stream, stop, &mut bytes)?;
        if bytes[size - 2..] != [0, 0] || bytes[8..size - 2].contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid RCON record terminator",
            ));
        }
        Ok(Self {
            id: i32::from_le_bytes(bytes[..4].try_into().expect("bounded frame")),
            kind: i32::from_le_bytes(bytes[4..8].try_into().expect("bounded frame")),
            body: bytes[8..size - 2].to_vec(),
        })
    }

    fn write(target: &mut impl Write, id: i32, kind: i32, bytes: &[u8]) -> io::Result<()> {
        let mut record = ((OVERHEAD + bytes.len()) as i32).to_le_bytes().to_vec();
        record.extend(id.to_le_bytes());
        record.extend(kind.to_le_bytes());
        record.extend(bytes);
        record.extend([0, 0]);
        target.write_all(&record)
    }
}

fn read_exact(stream: &mut TcpStream, stop: &AtomicBool, mut bytes: &mut [u8]) -> io::Result<()> {
    let deadline = std::time::Instant::now() + IDLE_TIMEOUT;
    while !bytes.is_empty() {
        if stop.load(Ordering::Acquire) || std::time::Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "RCON read ended"));
        }
        match stream.read(bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "RCON stream ended",
                ))
            }
            Ok(count) => bytes = &mut bytes[count..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn handle(
    mut stream: TcpStream,
    password: &[u8],
    commands: &mpsc::SyncSender<Request>,
    stop: &AtomicBool,
) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_POLL))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut authenticated = false;
    loop {
        let Frame { id, kind, body } = Frame::read(&mut stream, stop)?;
        if kind == 3 {
            authenticated = matches_password(password, &body);
            Frame::write(&mut stream, id, 0, &[])?;
            Frame::write(&mut stream, if authenticated { id } else { -1 }, 2, &[])?;
            if !authenticated {
                return Ok(());
            }
        } else if !authenticated {
            Frame::write(&mut stream, -1, 2, &[])?;
            return Ok(());
        } else if kind == 2 {
            let line = String::from_utf8(body)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid RCON command"))?;
            let (response, result) = mpsc::channel();
            if commands.try_send(Request { line, response }).is_err() {
                return Frame::write(&mut stream, id, 0, b"Server command queue unavailable");
            }
            let deadline = std::time::Instant::now() + IDLE_TIMEOUT;
            let mut output = loop {
                match result.recv_timeout(IO_POLL) {
                    Ok(output) => break output,
                    Err(mpsc::RecvTimeoutError::Timeout)
                        if !stop.load(Ordering::Acquire)
                            && std::time::Instant::now() < deadline => {}
                    Err(_) => return Ok(()),
                }
            };
            // RCON bodies are NUL-terminated. Command results are otherwise UTF-8.
            output.retain(|ch| ch != '\0');
            let mut text = output.as_str();
            while !text.is_empty() {
                let mut bytes = text.len().min(MAX_SIZE - OVERHEAD);
                while !text.is_char_boundary(bytes) {
                    bytes -= 1;
                }
                Frame::write(&mut stream, id, 0, &text.as_bytes()[..bytes])?;
                text = &text[bytes..];
            }
        } else if kind == 0 {
            Frame::write(&mut stream, id, 0, &[])?;
            Frame::write(&mut stream, id, 0, &[])?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported RCON record type",
            ));
        }
    }
}

fn matches_password(expected: &[u8], candidate: &[u8]) -> bool {
    let mut diff = expected.len() ^ candidate.len();
    for (index, byte) in expected.iter().enumerate() {
        diff |= usize::from(byte ^ candidate.get(index).copied().unwrap_or_default());
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn split_and_coalesced_frames_authorize_command_once_and_keep_signed_ids() {
        let address = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let (_listener, orders) = Listener::start(address, "test password".to_owned()).unwrap();
        let mut client = TcpStream::connect(address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let stop = AtomicBool::new(false);
        let mut frames = Vec::new();
        Frame::write(&mut frames, -3, 3, b"test password").unwrap();
        Frame::write(&mut frames, 42, 2, b"save").unwrap();
        Frame::write(&mut frames, 43, 0, b"").unwrap();
        client.write_all(&frames[..2]).unwrap();
        client.write_all(&frames[2..]).unwrap();
        let command = orders.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(command.line, "save");
        command.response.send("hello".to_owned()).unwrap();
        for (id, kind, body) in [
            (-3, 0, &b""[..]),
            (-3, 2, b""),
            (42, 0, b"hello"),
            (43, 0, b""),
            (43, 0, b""),
        ] {
            assert_eq!(
                Frame::read(&mut client, &stop).unwrap(),
                Frame {
                    id,
                    kind,
                    body: body.to_vec()
                }
            );
        }
        assert!(orders.try_recv().is_err());
    }

    #[test]
    fn empty_output_sends_only_sentinels_and_responses_stay_on_the_calling_socket() {
        let address = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let (_listener, orders) = Listener::start(address, "test password".to_owned()).unwrap();
        let stop = AtomicBool::new(false);
        let connect = || {
            let mut client = TcpStream::connect(address).unwrap();
            client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            Frame::write(&mut client, 7, 3, b"test password").unwrap();
            for kind in [0, 2] {
                assert_eq!(Frame::read(&mut client, &stop).unwrap(), Frame {
                    id: 7, kind, body: Vec::new(),
                });
            }
            client
        };
        let mut first = connect();
        let mut second = connect();
        for (stream, command) in [(&mut first, "empty"), (&mut second, "private")] {
            Frame::write(stream, 8, 2, command.as_bytes()).unwrap();
            Frame::write(stream, 9, 0, b"").unwrap();
        }
        for _ in 0..2 {
            let order = orders.recv_timeout(Duration::from_secs(2)).unwrap();
            let response = match order.line.as_str() {
                "empty" => String::new(),
                "private" => "only for second".to_owned(),
                _ => panic!("unexpected command"),
            };
            order.response.send(response).unwrap();
        }
        assert_eq!(Frame::read(&mut second, &stop).unwrap(), Frame {
            id: 8, kind: 0, body: b"only for second".to_vec(),
        });
        for stream in [&mut first, &mut second] {
            for _ in 0..2 {
                assert_eq!(Frame::read(stream, &stop).unwrap(), Frame {
                    id: 9, kind: 0, body: Vec::new(),
                });
            }
        }
        assert!(orders.try_recv().is_err());
    }

    #[test]
    fn malformed_and_unauthenticated_frames_never_dispatch() {
        let address = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let (_listener, orders) = Listener::start(address, "test password".to_owned()).unwrap();
        let stop = AtomicBool::new(false);
        let mut client = TcpStream::connect(address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        Frame::write(&mut client, 1, 2, b"save").unwrap();
        assert_eq!(Frame::read(&mut client, &stop).unwrap().id, -1);
        assert!(Frame::read(&mut client, &stop).is_err());
        for malformed in [
            0_i32.to_le_bytes().to_vec(),
            4097_i32.to_le_bytes().to_vec(),
            vec![10, 0, 0, 0, 1, 0, 0, 0, 3, 0, 0, 0, 7, 0],
        ] {
            let mut client = TcpStream::connect(address).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            client.write_all(&malformed).unwrap();
            assert!(Frame::read(&mut client, &stop).is_err());
        }
        assert!(orders.try_recv().is_err());
    }

    #[test]
    fn long_utf8_output_is_chunked_in_order_with_same_id() {
        let address = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let (_listener, orders) = Listener::start(address, "test password".to_owned()).unwrap();
        let mut client = TcpStream::connect(address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let stop = AtomicBool::new(false);
        Frame::write(&mut client, 1, 3, b"test password").unwrap();
        Frame::write(&mut client, 2, 2, b"players").unwrap();
        let response = orders
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .response;
        let output = "あ".repeat(2000);
        response.send(output.clone()).unwrap();
        assert_eq!(Frame::read(&mut client, &stop).unwrap().kind, 0);
        assert_eq!(Frame::read(&mut client, &stop).unwrap().kind, 2);
        let messages = [
            Frame::read(&mut client, &stop).unwrap(),
            Frame::read(&mut client, &stop).unwrap(),
        ];
        assert!(messages.iter().all(|m| m.id == 2
            && m.kind == 0
            && m.body.len() <= MAX_SIZE - OVERHEAD
            && std::str::from_utf8(&m.body).is_ok()));
        assert_eq!(
            messages
                .into_iter()
                .flat_map(|m| m.body)
                .collect::<Vec<_>>(),
            output.as_bytes()
        );
    }
}
