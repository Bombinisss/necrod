//! Coalesce only the already-ready receive batch. Never wait for another packet.
use std::io;
use std::net::{SocketAddr, UdpSocket};

#[derive(Default)]
pub(super) struct Acks(Vec<(SocketAddr, u32)>);

impl Acks {
    pub fn record(&mut self, peer: SocketAddr, sequence: u32) {
        self.0.push((peer, sequence));
    }
    pub fn flush(
        &mut self,
        socket: &UdpSocket,
        mut sent: impl FnMut(SocketAddr, u64),
    ) -> io::Result<()> {
        self.0.sort_unstable();
        self.0.dedup();
        for group in self.0.chunk_by(|a, b| a.0 == b.0) {
            let peer = group[0].0;
            let mut ranges = Vec::new();
            for &(_, seq) in group {
                match ranges.last_mut() {
                    Some((_, high)) if *high + 1 == seq => *high = seq,
                    _ => ranges.push((seq, seq)),
                }
            }
            let bytes = socket.send_to(&nec_raknet::build_acknowledge_ranges(&ranges), peer)?;
            sent(peer, bytes as u64);
        }
        self.0.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ready_burst_keeps_gaps_wrap_and_peers_separate() {
        let bind = || UdpSocket::bind("127.0.0.1:0").unwrap();
        let (server, a, b) = (bind(), bind(), bind());
        let mut q = Acks::default();
        for seq in [3, 0xffffff, 0, 1, 1, 4, 0xfffffe] {
            q.record(a.local_addr().unwrap(), seq);
        }
        q.record(b.local_addr().unwrap(), 2);
        let mut credited = std::collections::HashMap::new();
        q.flush(&server, |peer, bytes| assert!(credited.insert(peer, bytes).is_none())).unwrap();
        assert!(q.0.is_empty());
        for (client, ranges) in [
            (a, vec![(0, 1), (3, 4), (0xfffffe, 0xffffff)]),
            (b, vec![(2, 2)]),
        ] {
            client
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut buf = [0; 512];
            let n = client.recv(&mut buf).unwrap();
            assert_eq!(credited[&client.local_addr().unwrap()], n as u64);
            assert_eq!(buf[..n], nec_raknet::build_acknowledge_ranges(&ranges));
            client.set_nonblocking(true).unwrap();
            assert_eq!(
                client.recv(&mut buf).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
    }
}
