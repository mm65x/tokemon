//! Pure-Rust D-Bus 1.0 binary wire protocol marshaler, unmarshaler, and Unix-socket
//! session bus client.
//!
//! Designed specifically for Linux `org.kde.StatusNotifierItem`, `com.canonical.dbusmenu`,
//! and `org.freedesktop.Notifications` with zero C dependencies (`libdbus` not required)
//! so `x86_64` and `aarch64` Linux builds cross-compile cleanly.

use std::collections::HashMap;
use std::io;

/// D-Bus message types (protocol version 1).
pub const MSG_METHOD_CALL: u8 = 1;
pub const MSG_METHOD_RETURN: u8 = 2;
pub const MSG_ERROR: u8 = 3;
pub const MSG_SIGNAL: u8 = 4;

/// D-Bus header field codes.
const FIELD_PATH: u8 = 1;
const FIELD_INTERFACE: u8 = 2;
const FIELD_MEMBER: u8 = 3;
const FIELD_ERROR_NAME: u8 = 4;
const FIELD_REPLY_SERIAL: u8 = 5;
const FIELD_DESTINATION: u8 = 6;
const FIELD_SENDER: u8 = 7;
const FIELD_SIGNATURE: u8 = 8;

/// Strongly-typed D-Bus value representation covering all types used by SNI,
/// DBusMenu, Properties, Introspectable, and Freedesktop Notifications.
#[derive(Debug, Clone, PartialEq)]
pub enum DbusValue {
    Byte(u8),
    Bool(bool),
    Int32(i32),
    Uint32(u32),
    String(String),
    ObjectPath(String),
    Signature(String),
    Variant(Box<Self>),
    /// Typed array with explicit element signature (required when empty).
    Array {
        elem_sig: String,
        items: Vec<Self>,
    },
    Struct(Vec<Self>),
    DictEntry(Box<Self>, Box<Self>),
}

impl DbusValue {
    /// Compute the D-Bus type signature for this value.
    #[must_use]
    pub fn signature(&self) -> String {
        match self {
            Self::Byte(_) => "y".to_string(),
            Self::Bool(_) => "b".to_string(),
            Self::Int32(_) => "i".to_string(),
            Self::Uint32(_) => "u".to_string(),
            Self::String(_) => "s".to_string(),
            Self::ObjectPath(_) => "o".to_string(),
            Self::Signature(_) => "g".to_string(),
            Self::Variant(_) => "v".to_string(),
            Self::Array { elem_sig, .. } => format!("a{elem_sig}"),
            Self::Struct(fields) => {
                let mut s = String::from("(");
                for f in fields {
                    s.push_str(&f.signature());
                }
                s.push(')');
                s
            }
            Self::DictEntry(k, v) => format!("{{{}{}}}", k.signature(), v.signature()),
        }
    }

    #[must_use]
    pub fn variant(inner: Self) -> Self {
        Self::Variant(Box::new(inner))
    }

    #[must_use]
    pub fn string_dict(entries: Vec<(String, Self)>) -> Self {
        Self::Array {
            elem_sig: "{sv}".to_string(),
            items: entries
                .into_iter()
                .map(|(k, v)| {
                    Self::DictEntry(Box::new(Self::String(k)), Box::new(Self::variant(v)))
                })
                .collect(),
        }
    }

    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) | Self::ObjectPath(s) | Self::Signature(s) => Some(s.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_i32(&self) -> Option<i32> {
        match self {
            Self::Int32(n) => Some(*n),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_u32(&self) -> Option<u32> {
        match self {
            Self::Uint32(n) => Some(*n),
            _ => None,
        }
    }
}

/// Decoded or outgoing D-Bus message.
#[derive(Debug, Clone, PartialEq)]
pub struct DbusMessage {
    pub msg_type: u8,
    pub flags: u8,
    pub serial: u32,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub reply_serial: Option<u32>,
    pub destination: Option<String>,
    pub sender: Option<String>,
    pub body: Vec<DbusValue>,
}

impl DbusMessage {
    #[must_use]
    pub fn method_call(
        serial: u32,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<DbusValue>,
    ) -> Self {
        Self {
            msg_type: MSG_METHOD_CALL,
            flags: 0,
            serial,
            path: Some(path.to_string()),
            interface: Some(interface.to_string()),
            member: Some(member.to_string()),
            error_name: None,
            reply_serial: None,
            destination: Some(destination.to_string()),
            sender: None,
            body,
        }
    }

    #[must_use]
    pub fn method_return(
        serial: u32,
        reply_serial: u32,
        destination: Option<String>,
        body: Vec<DbusValue>,
    ) -> Self {
        Self {
            msg_type: MSG_METHOD_RETURN,
            flags: 0,
            serial,
            path: None,
            interface: None,
            member: None,
            error_name: None,
            reply_serial: Some(reply_serial),
            destination,
            sender: None,
            body,
        }
    }

    #[must_use]
    pub fn error_reply(
        serial: u32,
        reply_serial: u32,
        destination: Option<String>,
        error_name: &str,
        message: &str,
    ) -> Self {
        Self {
            msg_type: MSG_ERROR,
            flags: 0,
            serial,
            path: None,
            interface: None,
            member: None,
            error_name: Some(error_name.to_string()),
            reply_serial: Some(reply_serial),
            destination,
            sender: None,
            body: vec![DbusValue::String(message.to_string())],
        }
    }

    #[must_use]
    pub fn signal(
        serial: u32,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<DbusValue>,
    ) -> Self {
        Self {
            msg_type: MSG_SIGNAL,
            flags: 0,
            serial,
            path: Some(path.to_string()),
            interface: Some(interface.to_string()),
            member: Some(member.to_string()),
            error_name: None,
            reply_serial: None,
            destination: None,
            sender: None,
            body,
        }
    }

    /// Encode this message into a little-endian D-Bus 1.0 binary frame.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut body_buf = Vec::new();
        let mut body_sig = String::new();
        for val in &self.body {
            body_sig.push_str(&val.signature());
            marshal_value(&mut body_buf, val);
        }

        let mut fields: Vec<DbusValue> = Vec::new();
        if let Some(ref p) = self.path {
            fields.push(header_field(FIELD_PATH, DbusValue::ObjectPath(p.clone())));
        }
        if let Some(ref i) = self.interface {
            fields.push(header_field(FIELD_INTERFACE, DbusValue::String(i.clone())));
        }
        if let Some(ref m) = self.member {
            fields.push(header_field(FIELD_MEMBER, DbusValue::String(m.clone())));
        }
        if let Some(ref e) = self.error_name {
            fields.push(header_field(FIELD_ERROR_NAME, DbusValue::String(e.clone())));
        }
        if let Some(r) = self.reply_serial {
            fields.push(header_field(FIELD_REPLY_SERIAL, DbusValue::Uint32(r)));
        }
        if let Some(ref d) = self.destination {
            fields.push(header_field(
                FIELD_DESTINATION,
                DbusValue::String(d.clone()),
            ));
        }
        if !body_sig.is_empty() {
            fields.push(header_field(
                FIELD_SIGNATURE,
                DbusValue::Signature(body_sig),
            ));
        }

        let mut out = Vec::with_capacity(64 + body_buf.len());
        out.push(b'l'); // little-endian
        out.push(self.msg_type);
        out.push(self.flags);
        out.push(1); // D-Bus protocol version 1
        out.extend_from_slice(&(body_buf.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.serial.to_le_bytes());

        // Header fields array a(yv) starts at offset 12
        let fields_array = DbusValue::Array {
            elem_sig: "(yv)".to_string(),
            items: fields,
        };
        marshal_value(&mut out, &fields_array);

        // Header must be padded to an 8-byte boundary before body begins
        pad_to(&mut out, 8);
        out.extend_from_slice(&body_buf);
        out
    }

    /// Decode a complete D-Bus 1.0 binary frame (little-endian or big-endian).
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < 16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "D-Bus message shorter than minimum header",
            ));
        }
        let le = match bytes[0] {
            b'l' => true,
            b'B' => false,
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid D-Bus endian byte: {other}"),
                ));
            }
        };
        let msg_type = bytes[1];
        let flags = bytes[2];
        let version = bytes[3];
        if version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported D-Bus protocol version: {version}"),
            ));
        }
        let body_len = read_u32(bytes, 4, le)? as usize;
        let serial = read_u32(bytes, 8, le)?;

        let mut pos = 12usize;
        let fields_val = unmarshal_value(bytes, &mut pos, "a(yv)", le)?;
        align_pos(&mut pos, 8);

        let expected_end = pos.saturating_add(body_len);
        if bytes.len() < expected_end {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated D-Bus message body",
            ));
        }

        let mut path = None;
        let mut interface = None;
        let mut member = None;
        let mut error_name = None;
        let mut reply_serial = None;
        let mut destination = None;
        let mut sender = None;
        let mut signature = String::new();

        if let DbusValue::Array { items, .. } = fields_val {
            for item in items {
                if let DbusValue::Struct(mut pair) = item {
                    if pair.len() == 2 {
                        let val = match pair.pop() {
                            Some(DbusValue::Variant(inner)) => *inner,
                            Some(other) => other,
                            None => continue,
                        };
                        let Some(DbusValue::Byte(code)) = pair.pop() else {
                            continue;
                        };
                        match code {
                            FIELD_PATH => path = val.as_str().map(str::to_string),
                            FIELD_INTERFACE => interface = val.as_str().map(str::to_string),
                            FIELD_MEMBER => member = val.as_str().map(str::to_string),
                            FIELD_ERROR_NAME => error_name = val.as_str().map(str::to_string),
                            FIELD_REPLY_SERIAL => reply_serial = val.as_u32(),
                            FIELD_DESTINATION => destination = val.as_str().map(str::to_string),
                            FIELD_SENDER => sender = val.as_str().map(str::to_string),
                            FIELD_SIGNATURE => {
                                if let Some(sig) = val.as_str() {
                                    signature = sig.to_string();
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        let mut body = Vec::new();
        if !signature.is_empty() {
            let body_slice = &bytes[pos..expected_end];
            let mut body_pos = 0usize;
            for part_sig in split_signatures(&signature)? {
                body.push(unmarshal_value(body_slice, &mut body_pos, part_sig, le)?);
            }
        }

        Ok(Self {
            msg_type,
            flags,
            serial,
            path,
            interface,
            member,
            error_name,
            reply_serial,
            destination,
            sender,
            body,
        })
    }
}

fn header_field(code: u8, val: DbusValue) -> DbusValue {
    DbusValue::Struct(vec![DbusValue::Byte(code), DbusValue::variant(val)])
}

/// Alignment requirement in bytes for the first complete type in `sig`.
#[must_use]
pub fn sig_alignment(sig: &str) -> usize {
    match sig.as_bytes().first().copied() {
        Some(b'n' | b'q') => 2,
        Some(b'b' | b'i' | b'u' | b's' | b'o' | b'a' | b'h') => 4,
        Some(b'x' | b't' | b'd' | b'(' | b'{') => 8,
        _ => 1,
    }
}

fn pad_to(buf: &mut Vec<u8>, align: usize) {
    if align <= 1 {
        return;
    }
    let rem = buf.len() % align;
    if rem != 0 {
        buf.resize(buf.len() + (align - rem), 0);
    }
}

fn align_pos(pos: &mut usize, align: usize) {
    if align <= 1 {
        return;
    }
    let rem = *pos % align;
    if rem != 0 {
        *pos += align - rem;
    }
}

fn marshal_value(buf: &mut Vec<u8>, val: &DbusValue) {
    match val {
        DbusValue::Byte(b) => buf.push(*b),
        DbusValue::Bool(b) => {
            pad_to(buf, 4);
            buf.extend_from_slice(&u32::from(*b).to_le_bytes());
        }
        DbusValue::Int32(n) => {
            pad_to(buf, 4);
            buf.extend_from_slice(&n.to_le_bytes());
        }
        DbusValue::Uint32(n) => {
            pad_to(buf, 4);
            buf.extend_from_slice(&n.to_le_bytes());
        }
        DbusValue::String(s) | DbusValue::ObjectPath(s) => {
            pad_to(buf, 4);
            let bytes = s.as_bytes();
            buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            buf.extend_from_slice(bytes);
            buf.push(0);
        }
        DbusValue::Signature(s) => {
            let bytes = s.as_bytes();
            buf.push(bytes.len() as u8);
            buf.extend_from_slice(bytes);
            buf.push(0);
        }
        DbusValue::Variant(inner) => {
            let sig = inner.signature();
            let sig_bytes = sig.as_bytes();
            buf.push(sig_bytes.len() as u8);
            buf.extend_from_slice(sig_bytes);
            buf.push(0);
            marshal_value(buf, inner);
        }
        DbusValue::Array { elem_sig, items } => {
            pad_to(buf, 4);
            let len_pos = buf.len();
            buf.extend_from_slice(&0_u32.to_le_bytes());
            let elem_align = sig_alignment(elem_sig);
            // D-Bus spec: pad to element alignment after length even when array is empty
            pad_to(buf, elem_align);
            let start = buf.len();
            for item in items {
                marshal_value(buf, item);
            }
            let byte_len = (buf.len() - start) as u32;
            buf[len_pos..len_pos + 4].copy_from_slice(&byte_len.to_le_bytes());
        }
        DbusValue::Struct(fields) => {
            pad_to(buf, 8);
            for f in fields {
                marshal_value(buf, f);
            }
        }
        DbusValue::DictEntry(k, v) => {
            pad_to(buf, 8);
            marshal_value(buf, k);
            marshal_value(buf, v);
        }
    }
}

fn read_u32(bytes: &[u8], offset: usize, le: bool) -> io::Result<u32> {
    let slice: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF reading u32"))?
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid u32 slice"))?;
    Ok(if le {
        u32::from_le_bytes(slice)
    } else {
        u32::from_be_bytes(slice)
    })
}

fn read_i32(bytes: &[u8], offset: usize, le: bool) -> io::Result<i32> {
    Ok(read_u32(bytes, offset, le)? as i32)
}

fn read_string_nul(bytes: &[u8], pos: &mut usize, le: bool) -> io::Result<String> {
    align_pos(pos, 4);
    let len = read_u32(bytes, *pos, le)? as usize;
    *pos += 4;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "string length overflow"))?;
    let raw = bytes
        .get(*pos..end)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated D-Bus string"))?;
    let text = std::str::from_utf8(raw)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        .to_string();
    *pos = end + 1; // skip trailing NUL
    if *pos > bytes.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "missing NUL terminator",
        ));
    }
    Ok(text)
}

fn read_signature_nul(bytes: &[u8], pos: &mut usize) -> io::Result<String> {
    let len = *bytes
        .get(*pos)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated signature len"))?
        as usize;
    *pos += 1;
    let end = *pos + len;
    let raw = bytes
        .get(*pos..end)
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated signature"))?;
    let sig = std::str::from_utf8(raw)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        .to_string();
    *pos = end + 1;
    if *pos > bytes.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "missing signature NUL",
        ));
    }
    Ok(sig)
}

/// Split a concatenated D-Bus signature string into its top-level complete type signatures.
pub fn split_signatures(sig: &str) -> io::Result<Vec<&str>> {
    let bytes = sig.as_bytes();
    let mut i = 0usize;
    let mut parts = Vec::new();
    while i < bytes.len() {
        let start = i;
        i = advance_one_signature(bytes, i)?;
        parts.push(&sig[start..i]);
    }
    Ok(parts)
}

fn advance_one_signature(bytes: &[u8], mut i: usize) -> io::Result<usize> {
    let Some(&ch) = bytes.get(i) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected end of signature",
        ));
    };
    match ch {
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g'
        | b'v' | b'h' => Ok(i + 1),
        b'a' => advance_one_signature(bytes, i + 1),
        b'(' => {
            i += 1;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            if depth != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unclosed struct signature",
                ));
            }
            Ok(i)
        }
        b'{' => {
            i += 1;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            if depth != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unclosed dict-entry signature",
                ));
            }
            Ok(i)
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported signature char: {}", other as char),
        )),
    }
}

#[allow(clippy::too_many_lines)]
fn unmarshal_value(bytes: &[u8], pos: &mut usize, sig: &str, le: bool) -> io::Result<DbusValue> {
    match sig.as_bytes().first().copied() {
        Some(b'y') => {
            let b = *bytes
                .get(*pos)
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "EOF reading byte"))?;
            *pos += 1;
            Ok(DbusValue::Byte(b))
        }
        Some(b'b') => {
            align_pos(pos, 4);
            let n = read_u32(bytes, *pos, le)?;
            *pos += 4;
            Ok(DbusValue::Bool(n != 0))
        }
        Some(b'i') => {
            align_pos(pos, 4);
            let n = read_i32(bytes, *pos, le)?;
            *pos += 4;
            Ok(DbusValue::Int32(n))
        }
        Some(b'u') => {
            align_pos(pos, 4);
            let n = read_u32(bytes, *pos, le)?;
            *pos += 4;
            Ok(DbusValue::Uint32(n))
        }
        Some(b'n' | b'q') => {
            align_pos(pos, 2);
            let slice: [u8; 2] = bytes
                .get(*pos..*pos + 2)
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "EOF reading u16"))?
                .try_into()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid u16"))?;
            *pos += 2;
            let n = if le {
                u16::from_le_bytes(slice)
            } else {
                u16::from_be_bytes(slice)
            };
            Ok(DbusValue::Uint32(u32::from(n)))
        }
        Some(b'x' | b't' | b'd') => {
            align_pos(pos, 8);
            if *pos + 8 > bytes.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "EOF reading 64-bit scalar",
                ));
            }
            *pos += 8;
            Ok(DbusValue::Uint32(0))
        }
        Some(b's') => Ok(DbusValue::String(read_string_nul(bytes, pos, le)?)),
        Some(b'o') => Ok(DbusValue::ObjectPath(read_string_nul(bytes, pos, le)?)),
        Some(b'g') => Ok(DbusValue::Signature(read_signature_nul(bytes, pos)?)),
        Some(b'v') => {
            let inner_sig = read_signature_nul(bytes, pos)?;
            let inner = unmarshal_value(bytes, pos, &inner_sig, le)?;
            Ok(DbusValue::Variant(Box::new(inner)))
        }
        Some(b'a') => {
            let elem_sig = &sig[1..];
            align_pos(pos, 4);
            let byte_len = read_u32(bytes, *pos, le)? as usize;
            *pos += 4;
            align_pos(pos, sig_alignment(elem_sig));
            let end = pos.checked_add(byte_len).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "array length overflow")
            })?;
            if end > bytes.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated D-Bus array",
                ));
            }
            let mut items = Vec::new();
            while *pos < end {
                items.push(unmarshal_value(bytes, pos, elem_sig, le)?);
            }
            Ok(DbusValue::Array {
                elem_sig: elem_sig.to_string(),
                items,
            })
        }
        Some(b'(') if sig.ends_with(')') => {
            align_pos(pos, 8);
            let inner = &sig[1..sig.len() - 1];
            let mut fields = Vec::new();
            for part in split_signatures(inner)? {
                fields.push(unmarshal_value(bytes, pos, part, le)?);
            }
            Ok(DbusValue::Struct(fields))
        }
        Some(b'{') if sig.ends_with('}') => {
            align_pos(pos, 8);
            let inner = &sig[1..sig.len() - 1];
            let parts = split_signatures(inner)?;
            if parts.len() != 2 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "dict entry must have 2 types",
                ));
            }
            let k = unmarshal_value(bytes, pos, parts[0], le)?;
            let v = unmarshal_value(bytes, pos, parts[1], le)?;
            Ok(DbusValue::DictEntry(Box::new(k), Box::new(v)))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported D-Bus signature: {sig}"),
        )),
    }
}

/// Parsed D-Bus Unix transport address (`unix:path=...` or `unix:abstract=...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnixBusAddress {
    Path(String),
    Abstract(String),
}

/// Parse `DBUS_SESSION_BUS_ADDRESS` into the first supported `unix:` endpoint.
#[must_use]
pub fn parse_bus_address(raw: &str) -> Option<UnixBusAddress> {
    for entry in raw.split(';') {
        let Some(rest) = entry.trim().strip_prefix("unix:") else {
            continue;
        };
        let mut params: HashMap<&str, String> = HashMap::new();
        for kv in rest.split(',') {
            if let Some((k, v)) = kv.split_once('=') {
                params.insert(k.trim(), percent_decode(v.trim()));
            }
        }
        if let Some(p) = params.remove("path") {
            if !p.is_empty() {
                return Some(UnixBusAddress::Path(p));
            }
        }
        if let Some(a) = params.remove("abstract") {
            if !a.is_empty() {
                return Some(UnixBusAddress::Abstract(a));
            }
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Hex-encode decimal UID ASCII bytes for D-Bus SASL `AUTH EXTERNAL`.
#[must_use]
pub fn encode_uid_hex(uid: u32) -> String {
    use std::fmt::Write;
    let dec = uid.to_string();
    let mut out = String::with_capacity(dec.len() * 2);
    for b in dec.as_bytes() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Compute total length of a D-Bus frame given its first 16 bytes (fixed header + header-fields array length).
pub fn frame_total_len(header16: &[u8; 16]) -> io::Result<usize> {
    let le = match header16[0] {
        b'l' => true,
        b'B' => false,
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid D-Bus endian byte: {other}"),
            ));
        }
    };
    let body_len = read_u32(header16, 4, le)? as usize;
    let fields_len = read_u32(header16, 12, le)? as usize;
    let header_unpadded = 16usize.saturating_add(fields_len);
    let rem = header_unpadded % 8;
    let header_len = if rem == 0 {
        header_unpadded
    } else {
        header_unpadded + (8 - rem)
    };
    // Guard against absurd/malformed frame sizes (> 64 MiB)
    let total = header_len.saturating_add(body_len);
    if total > 64 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "D-Bus message exceeds 64 MiB safety limit",
        ));
    }
    Ok(total)
}

#[cfg(unix)]
pub mod transport {
    use std::collections::VecDeque;
    use std::env;
    use std::io::{self, Read, Write};
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    use super::{
        encode_uid_hex, frame_total_len, parse_bus_address, DbusMessage, DbusValue, UnixBusAddress,
        MSG_ERROR, MSG_METHOD_RETURN,
    };

    /// Synchronous D-Bus session bus connection over a Unix domain socket.
    pub struct SessionBus {
        stream: UnixStream,
        next_serial: u32,
        queued: VecDeque<DbusMessage>,
        pub unique_name: String,
    }

    impl SessionBus {
        /// Connect to the current user's D-Bus session bus and authenticate via `EXTERNAL`.
        pub fn connect() -> io::Result<Self> {
            let uid = current_uid()?;
            let addr = resolve_session_address(uid)?;
            let mut stream = connect_unix_address(&addr)?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;

            authenticate_external(&mut stream, uid)?;

            let mut bus = Self {
                stream,
                next_serial: 1,
                queued: VecDeque::new(),
                unique_name: String::new(),
            };

            let reply = bus.call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "Hello",
                Vec::new(),
            )?;
            let unique = reply
                .body
                .first()
                .and_then(DbusValue::as_str)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Hello reply missing unique name",
                    )
                })?
                .to_string();
            bus.unique_name = unique;
            Ok(bus)
        }

        pub fn alloc_serial(&mut self) -> u32 {
            let s = self.next_serial;
            self.next_serial = self.next_serial.wrapping_add(1).max(1);
            s
        }

        pub fn send(&mut self, msg: &DbusMessage) -> io::Result<()> {
            let bytes = msg.encode();
            self.stream.write_all(&bytes)?;
            self.stream.flush()
        }

        /// Send a method call and wait for the matching reply, queueing any unrelated
        /// incoming calls/signals for the main dispatch loop.
        pub fn call(
            &mut self,
            destination: &str,
            path: &str,
            interface: &str,
            member: &str,
            body: Vec<DbusValue>,
        ) -> io::Result<DbusMessage> {
            let serial = self.alloc_serial();
            let req = DbusMessage::method_call(serial, destination, path, interface, member, body);
            self.send(&req)?;

            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("timed out waiting for D-Bus reply to {interface}.{member}"),
                    ));
                }
                self.stream.set_read_timeout(Some(remaining))?;
                let msg = self.read_raw_message()?;
                if (msg.msg_type == MSG_METHOD_RETURN || msg.msg_type == MSG_ERROR)
                    && msg.reply_serial == Some(serial)
                {
                    if msg.msg_type == MSG_ERROR {
                        let err_name = msg
                            .error_name
                            .unwrap_or_else(|| "org.freedesktop.DBus.Error.Failed".to_string());
                        let err_text = msg
                            .body
                            .first()
                            .and_then(DbusValue::as_str)
                            .unwrap_or("D-Bus error");
                        return Err(io::Error::other(format!("{err_name}: {err_text}")));
                    }
                    return Ok(msg);
                }
                self.queued.push_back(msg);
            }
        }

        /// Wait up to `timeout` for the next incoming message (returns `Ok(None)` on timeout).
        pub fn next_message(&mut self, timeout: Duration) -> io::Result<Option<DbusMessage>> {
            if let Some(msg) = self.queued.pop_front() {
                return Ok(Some(msg));
            }
            self.stream
                .set_read_timeout(Some(timeout.max(Duration::from_millis(10))))?;
            match self.read_raw_message() {
                Ok(msg) => Ok(Some(msg)),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    Ok(None)
                }
                Err(e) => Err(e),
            }
        }

        fn read_raw_message(&mut self) -> io::Result<DbusMessage> {
            let mut hdr = [0u8; 16];
            self.stream.read_exact(&mut hdr)?;
            let total_len = frame_total_len(&hdr)?;
            let mut frame = vec![0u8; total_len];
            frame[..16].copy_from_slice(&hdr);
            if total_len > 16 {
                // Once header bytes arrived, wait up to 2s for the rest of the frame
                self.stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                self.stream.read_exact(&mut frame[16..])?;
            }
            DbusMessage::decode(&frame)
        }
    }

    fn current_uid() -> io::Result<u32> {
        #[cfg(target_os = "linux")]
        {
            if let Ok(meta) = std::fs::metadata("/proc/self") {
                return Ok(meta.uid());
            }
        }
        if let Ok(meta) = std::fs::metadata(crate::paths::home_dir()) {
            return Ok(meta.uid());
        }
        Err(io::Error::other("could not determine current Unix UID"))
    }

    fn resolve_session_address(uid: u32) -> io::Result<UnixBusAddress> {
        if let Ok(raw) = env::var("DBUS_SESSION_BUS_ADDRESS") {
            if let Some(addr) = parse_bus_address(&raw) {
                return Ok(addr);
            }
        }
        if let Ok(runtime_dir) = env::var("XDG_RUNTIME_DIR") {
            let candidate = format!("{}/bus", runtime_dir.trim_end_matches('/'));
            if std::path::Path::new(&candidate).exists() {
                return Ok(UnixBusAddress::Path(candidate));
            }
        }
        let fallback = format!("/run/user/{uid}/bus");
        if std::path::Path::new(&fallback).exists() {
            return Ok(UnixBusAddress::Path(fallback));
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "D-Bus session bus not found (DBUS_SESSION_BUS_ADDRESS is unset and /run/user/$UID/bus does not exist)",
        ))
    }

    fn connect_unix_address(addr: &UnixBusAddress) -> io::Result<UnixStream> {
        match addr {
            UnixBusAddress::Path(path) => UnixStream::connect(path),
            #[cfg(target_os = "linux")]
            UnixBusAddress::Abstract(name) => {
                use std::os::linux::net::SocketAddrExt;
                use std::os::unix::net::SocketAddr;
                let sock_addr = SocketAddr::from_abstract_name(name.as_bytes())?;
                UnixStream::connect_addr(&sock_addr)
            }
            #[cfg(not(target_os = "linux"))]
            UnixBusAddress::Abstract(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "abstract Unix sockets are only supported on Linux",
            )),
        }
    }

    fn authenticate_external(stream: &mut UnixStream, uid: u32) -> io::Result<()> {
        let hex = encode_uid_hex(uid);
        let auth = format!("\0AUTH EXTERNAL {hex}\r\n");
        stream.write_all(auth.as_bytes())?;
        stream.flush()?;

        let line = read_crlf_line(stream)?;
        if !line.starts_with("OK ") {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("D-Bus EXTERNAL auth rejected: {line}"),
            ));
        }

        stream.write_all(b"BEGIN\r\n")?;
        stream.flush()?;
        Ok(())
    }

    fn read_crlf_line(stream: &mut UnixStream) -> io::Result<String> {
        let mut buf = Vec::with_capacity(64);
        let mut byte = [0u8; 1];
        while buf.len() < 4096 {
            stream.read_exact(&mut byte)?;
            buf.push(byte[0]);
            if buf.ends_with(b"\r\n") {
                buf.truncate(buf.len() - 2);
                return Ok(String::from_utf8_lossy(&buf).into_owned());
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "D-Bus auth line too long",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_method_call_and_complex_sni_structures() {
        // Test StatusNotifierItem IconPixmap a(iiay) + ToolTip (sa(iiay)ss) + DBusMenu (u(ia{sv}av))
        let pixmap = DbusValue::Array {
            elem_sig: "(iiay)".to_string(),
            items: vec![DbusValue::Struct(vec![
                DbusValue::Int32(2),
                DbusValue::Int32(2),
                DbusValue::Array {
                    elem_sig: "y".to_string(),
                    items: vec![
                        DbusValue::Byte(255),
                        DbusValue::Byte(10),
                        DbusValue::Byte(20),
                        DbusValue::Byte(30),
                    ],
                },
            ])],
        };
        let tooltip = DbusValue::Struct(vec![
            DbusValue::String(String::new()),
            DbusValue::Array {
                elem_sig: "(iiay)".to_string(),
                items: Vec::new(), // empty struct array tests spec alignment padding!
            },
            DbusValue::String("Tokemon".to_string()),
            DbusValue::String("Today: $12.40".to_string()),
        ]);
        let props = DbusValue::string_dict(vec![
            (
                "Title".to_string(),
                DbusValue::String("Tokemon".to_string()),
            ),
            ("IconPixmap".to_string(), pixmap),
            ("ToolTip".to_string(), tooltip),
            ("ItemIsMenu".to_string(), DbusValue::Bool(false)),
        ]);

        let msg = DbusMessage::method_return(42, 7, Some(":1.99".to_string()), vec![props.clone()]);
        let bytes = msg.encode();
        let hdr16: [u8; 16] = bytes[..16].try_into().unwrap();
        assert_eq!(frame_total_len(&hdr16).unwrap(), bytes.len());

        let decoded = DbusMessage::decode(&bytes).unwrap();
        assert_eq!(decoded.msg_type, MSG_METHOD_RETURN);
        assert_eq!(decoded.serial, 42);
        assert_eq!(decoded.reply_serial, Some(7));
        assert_eq!(decoded.destination.as_deref(), Some(":1.99"));
        assert_eq!(decoded.body, vec![props]);
    }

    #[test]
    fn parses_unix_session_bus_addresses_with_percent_decoding() {
        assert_eq!(
            parse_bus_address("unix:path=/run/user/1000/bus"),
            Some(UnixBusAddress::Path("/run/user/1000/bus".to_string()))
        );
        assert_eq!(
            parse_bus_address("unix:path=/tmp/my%20bus/sock,guid=abc123"),
            Some(UnixBusAddress::Path("/tmp/my bus/sock".to_string()))
        );
        assert_eq!(
            parse_bus_address("unix:abstract=/tmp/dbus-xyz,guid=1234"),
            Some(UnixBusAddress::Abstract("/tmp/dbus-xyz".to_string()))
        );
        assert_eq!(parse_bus_address("tcp:host=127.0.0.1,port=1234"), None);
    }

    #[test]
    fn encodes_uid_hex_for_sasl_external() {
        assert_eq!(encode_uid_hex(1000), "31303030");
        assert_eq!(encode_uid_hex(0), "30");
    }
}
