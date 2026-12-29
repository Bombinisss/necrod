//! Server commands on the wire (`M5-ZOMBIES.md` 6e): `ReceiveCommand` (113) in,
//! `Teleport` (223) and `ChatMessageToPlayer` (273) out.

use crate::writer::{put_f32, put_i16, put_i32, put_utf};
use crate::{DecodeError, Reader};

/// `ReceiveCommand`: one `utf16`, the whole command line including the leading `/`.
pub fn decode_command(payload: &[u8]) -> Result<String, DecodeError> {
    let mut reader = Reader::new(payload);
    reader.utf()
}

/// `Teleport` (223), server to client: `OnlinePlayer` (`i16` id) and three `f32`.
pub fn encode_teleport(online_id: i16, x: f32, y: f32, z: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(14);
    put_i16(&mut out, online_id);
    put_f32(&mut out, x);
    put_f32(&mut out, y);
    put_f32(&mut out, z);
    out
}

/// `Teleport` as the server reads it (the client sends the same body).
pub fn decode_teleport(payload: &[u8]) -> Result<(i16, f32, f32, f32), DecodeError> {
    let mut reader = Reader::new(payload);
    Ok((reader.i16()?, reader.f32()?, reader.f32()?, reader.f32()?))
}

/// `ChatMessageToPlayer` (273): `i32 chatId`, `utf16 author`, `utf16 text` (`M7` 2).
pub fn encode_chat_message(chat_id: i32, author: &str, text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    put_i32(&mut out, chat_id);
    put_utf(&mut out, author);
    put_utf(&mut out, text);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_line_is_one_string() {
        let mut body = Vec::new();
        put_utf(&mut body, "/tpto 1,2,3");
        assert_eq!(decode_command(&body).unwrap(), "/tpto 1,2,3");
    }

    #[test]
    fn teleport_is_an_id_and_three_floats() {
        let body = encode_teleport(3, 10.5, 20.5, 0.0);
        assert_eq!(body.len(), 14);
        assert_eq!(decode_teleport(&body).unwrap(), (3, 10.5, 20.5, 0.0));
    }

    #[test]
    fn a_chat_message_is_id_author_text() {
        let body = encode_chat_message(5, "", "hi");
        assert_eq!(body, [0, 0, 0, 5, 0, 0, 0, 2, b'h', b'i']);
    }
}
