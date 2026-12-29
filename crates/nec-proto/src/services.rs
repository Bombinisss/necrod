//! Common structures carried by the Build 42 multiplayer service packets.

pub use crate::writer::{put_f32, put_i16, put_i32, put_i64, put_utf};
pub use crate::Reader;

pub struct RoleWire<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub colour: [f32; 4],
    pub position: i32,
    pub capabilities: &'a [u8],
    pub read_only: bool,
}

impl RoleWire<'_> {
    pub fn write(&self, out: &mut Vec<u8>) {
        put_utf(out, self.name);
        put_utf(out, self.description);
        for component in self.colour {
            put_f32(out, component);
        }
        put_i32(out, self.position);
        out.push(self.capabilities.len() as u8);
        out.extend_from_slice(self.capabilities);
        out.push(u8::from(self.read_only));
    }
}
