//! Stock TableNetworkUtils, used by client commands and global object systems.
use crate::item::ItemRecord;
use crate::writer::{put_f64, put_i32, put_utf};
use crate::{DecodeError, Reader};

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Text(String),
    Number(f64),
    Table(Table),
    Bool(bool),
    Item(ItemRecord),
    Direction(u8),
    DeadBody(i16, u8),
}

pub type Table = Vec<(Value, Value)>;

impl Value {
    pub fn get<'a>(table: &'a Table, name: &str) -> Option<&'a Self> {
        table.iter().rev().find_map(|(key, value)| match key {
            Self::Text(key) if key == name => Some(value),
            _ => None,
        })
    }

    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Self::Number(n)
                if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(n) && n.fract() == 0.0 =>
            {
                Some(*n as i32)
            }
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            _ => None,
        }
    }
}

fn read_value(reader: &mut Reader<'_>, depth: u8) -> Result<Value, DecodeError> {
    Ok(match reader.u8()? {
        0 => Value::Text(reader.utf()?),
        1 => {
            let number = reader.f64()?;
            if !number.is_finite() {
                return Err(DecodeError::BadItem("nonfinite table number"));
            }
            Value::Number(number)
        }
        2 => Value::Table(read_table(reader, depth + 1)?),
        3 => Value::Bool(reader.bool()?),
        4 => {
            let size = reader.i32()?;
            let size =
                usize::try_from(size).map_err(|_| DecodeError::BadItem("table item size"))?;
            Value::Item(ItemRecord::from_bytes(reader.take(size)?.to_vec())?)
        }
        5 => Value::Direction(reader.u8()?),
        6 => Value::DeadBody(reader.i16()?, reader.u8()?),
        _ => return Err(DecodeError::BadItem("unsupported table value")),
    })
}

fn read_table(reader: &mut Reader<'_>, depth: u8) -> Result<Table, DecodeError> {
    let count = reader.i32()?;
    if depth > 8 || !(0..=4096).contains(&count) || count as usize > reader.remaining() / 4 {
        return Err(DecodeError::BadItem("table entry count or nesting"));
    }
    (0..count)
        .map(|_| Ok((read_value(reader, depth)?, read_value(reader, depth)?)))
        .collect()
}

pub fn read(reader: &mut Reader<'_>) -> Result<Table, DecodeError> {
    read_table(reader, 0)
}

fn write_value(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Text(value) => {
            out.push(0);
            put_utf(out, value);
        }
        Value::Number(value) => {
            out.push(1);
            put_f64(out, *value);
        }
        Value::Table(value) => {
            out.push(2);
            write(value, out);
        }
        Value::Bool(value) => out.extend([3, (*value).into()]),
        Value::Item(value) => {
            out.push(4);
            put_i32(out, value.as_bytes().len() as i32);
            out.extend_from_slice(value.as_bytes());
        }
        Value::Direction(value) => out.extend([5, *value]),
        Value::DeadBody(id, kind) => {
            out.push(6);
            out.extend(id.to_be_bytes());
            out.push(*kind);
        }
    }
}

pub fn write(entries: &Table, out: &mut Vec<u8>) {
    put_i32(out, entries.len() as i32);
    for (key, value) in entries {
        write_value(key, out);
        write_value(value, out);
    }
}

/// Save-side KahluaTable values for the supported primitive and nested types.
pub fn write_save(entries: &Table, out: &mut Vec<u8>) {
    let supported = |value: &Value| {
        matches!(
            value,
            Value::Text(_) | Value::Number(_) | Value::Bool(_) | Value::Table(_)
        )
    };
    put_i32(
        out,
        entries
            .iter()
            .filter(|(key, value)| supported(key) && supported(value))
            .count() as i32,
    );
    for (key, value) in entries
        .iter()
        .filter(|(key, value)| supported(key) && supported(value))
    {
        for value in [key, value] {
            if let Value::Table(table) = value {
                out.push(2);
                write_save(table, out);
            } else {
                write_value(value, out);
            }
        }
    }
}

pub fn object_message(kind: u8, system: &str, at: (i32, i32, i32), values: &Table) -> Vec<u8> {
    let mut out = vec![kind];
    put_utf(&mut out, system);
    put_i32(&mut out, at.0);
    put_i32(&mut out, at.1);
    out.push(at.2 as i8 as u8);
    if kind != 4 {
        write(values, &mut out);
    }
    out
}

/// Persisted KahluaTable uses the same primitive values with different type tags.
pub fn write_save_numbers(entries: &[(&str, f64)], out: &mut Vec<u8>) {
    put_i32(out, entries.len() as i32);
    for (key, value) in entries {
        out.push(0);
        put_utf(out, key);
        out.push(1);
        put_f64(out, *value);
    }
}

#[derive(Debug, PartialEq)]
pub struct Command {
    pub slot: u8,
    pub module: String,
    pub verb: String,
    pub args: Table,
}

impl Command {
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);
        let slot = reader.u8()?;
        let command = Self::read_body(slot, &mut reader)?;
        reader.finish()?;
        Ok(command)
    }

    pub fn read_body(slot: u8, reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let module = reader.utf()?;
        let verb = reader.utf()?;
        let args = if reader.bool()? {
            read(reader)?
        } else {
            Vec::new()
        };
        Ok(Self {
            slot,
            module,
            verb,
            args,
        })
    }

    pub fn encode_server(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_utf(&mut out, &self.module);
        put_utf(&mut out, &self.verb);
        out.push(u8::from(!self.args.is_empty()));
        if !self.args.is_empty() {
            write(&self.args, &mut out);
        }
        out
    }

    pub fn integer(&self, name: &str) -> Option<i32> {
        Value::get(&self.args, name)?.as_i32()
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        Value::get(&self.args, name)?.as_text()
    }
}

#[test]
fn server_command_preserves_the_stock_dead_body_reference() {
    // Stock 42.23.0 butDrop frame 92, sent after registering body 2521.
    let hex = "000c616e696d616c436f727073650007627574636865720100000002000006636f727073650609d9040000086f6e6c696e654944014010000000000000";
    let bytes: Vec<_> = (0..hex.len()).step_by(2)
        .map(|p| u8::from_str_radix(&hex[p..p + 2], 16).unwrap()).collect();
    let mut reader = Reader::new(&bytes);
    let command = Command::read_body(0, &mut reader).unwrap();
    assert_eq!(command.module, "animalCorpse");
    assert_eq!(command.verb, "butcher");
    assert_eq!(command.integer("onlineID"), Some(4));
    assert_eq!(Value::get(&command.args, "corpse"), Some(&Value::DeadBody(2521, 4)));
    assert_eq!(reader.remaining(), 0);
    assert_eq!(command.encode_server(), bytes);
}
