//! Counts the pages of an untrusted invoice PDF before a paid Textract call.
//!
//! Follows the page tree from the trailer, as pdfjs does, including objects
//! stored in compressed or encrypted object streams.

use std::collections::{HashMap, HashSet};

use aes::cipher::block_padding::{NoPadding, Pkcs7};
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use base64::Engine;
use md5::{Digest, Md5};
use sha2::{Sha256, Sha384, Sha512};

use crate::error::{TrpcCode, TrpcError};

/// All object streams of a document together may not inflate past this.
const MAX_INFLATED_BYTES: usize = 64 * 1024 * 1024;
/// Bytes read while resolving references; overlapping members share it.
const MAX_RESOLVED_BYTES: usize = 64 * 1024 * 1024;
const MAX_OBJECTS: usize = 250_000;
const MAX_VALUES_PER_OBJECT: usize = 200_000;
/// Values kept while resolving references, for the whole document.
const MAX_RESOLVED_VALUES: usize = 500_000;
const MAX_DEPTH: usize = 64;
const MAX_REFERENCE_HOPS: usize = 16;

const PASSWORD_PADDING: [u8; 32] = [
    0x28, 0xbf, 0x4e, 0x5e, 0x4e, 0x75, 0x8a, 0x41, 0x64, 0x00, 0x4e, 0x56, 0xff, 0xfa, 0x01, 0x08,
    0x2e, 0x2e, 0x00, 0xb6, 0xd0, 0x68, 0x3e, 0x80, 0x2f, 0x0c, 0xa9, 0xfe, 0x64, 0x53, 0x69, 0x7a,
];

type Parsed<T> = Result<T, &'static str>;

/// Validates a PDF payload before paid Textract extraction:
/// - rejects payloads whose pages cannot be read (`AI_VISION_PDF_INVALID`)
/// - rejects PDFs whose page count is not exactly 1 (`AI_VISION_PDF_PAGE_LIMIT`)
pub fn assert_single_page_pdf(document_base64: &str) -> Result<(), TrpcError> {
    let pages = base64::engine::general_purpose::STANDARD
        .decode(document_base64.trim())
        .map_err(|_| "payload is not base64")
        .and_then(|bytes| count_pages(&bytes));
    let (message, code) = match pages {
        Ok(1) => return Ok(()),
        Ok(_) => (
            "Synchronous invoice extraction accepts exactly one PDF page",
            "AI_VISION_PDF_PAGE_LIMIT",
        ),
        Err(reason) => {
            tracing::info!(
                reason,
                "Invoice PDF preflight could not validate the document"
            );
            (
                "Invoice PDF could not be validated before extraction",
                "AI_VISION_PDF_INVALID",
            )
        }
    };
    Err(TrpcError::new(TrpcCode::BadRequest, message).with_error_code(code))
}

/// Page count, where 2 stands for two or more.
fn count_pages(bytes: &[u8]) -> Parsed<usize> {
    if !bytes.starts_with(b"%PDF-") {
        return Err("missing PDF header");
    }
    let mut document = Document::scan(bytes)?;
    document.load_object_streams()?;
    document.count_leaves()
}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Real,
    Ref(u32),
    Name(Vec<u8>),
    Text(Vec<u8>),
    Array(Vec<Value>),
    Dict(Dict),
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Dict(HashMap<Vec<u8>, Value>);

impl Dict {
    fn get(&self, key: &str) -> Value {
        self.0.get(key.as_bytes()).cloned().unwrap_or(Value::Null)
    }

    fn has(&self, key: &str) -> bool {
        self.0.contains_key(key.as_bytes())
    }

    fn is_type(&self, name: &str) -> bool {
        matches!(self.0.get(b"Type".as_slice()), Some(Value::Name(n)) if n == name.as_bytes())
    }
}

fn is_space(b: u8) -> bool {
    matches!(b, 0 | b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

fn is_delimiter(b: u8) -> bool {
    is_space(b)
        || matches!(
            b,
            b'/' | b'<' | b'>' | b'[' | b']' | b'(' | b')' | b'{' | b'}' | b'%'
        )
}

fn hex_digit(b: u8) -> Option<u8> {
    char::from(b)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    values_left: usize,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8], pos: usize, values_left: usize) -> Self {
        Self {
            bytes,
            pos,
            values_left,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while let Some(b) = self.peek() {
            if b == b'%' {
                while self.peek().is_some_and(|b| b != b'\n' && b != b'\r') {
                    self.pos += 1;
                }
            } else if is_space(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn eat(&mut self, token: &[u8]) -> bool {
        let found = self.bytes[self.pos..].starts_with(token);
        if found {
            self.pos += token.len();
        }
        found
    }

    fn eat_keyword(&mut self, word: &[u8]) -> bool {
        let end = self.pos + word.len();
        let found = self.bytes[self.pos..].starts_with(word)
            && self.bytes.get(end).is_none_or(|&b| is_delimiter(b));
        if found {
            self.pos = end;
        }
        found
    }

    fn digits(&mut self) -> Option<u64> {
        let start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse()
            .ok()
    }

    /// `N G` followed by `keyword`; the position only moves on a match.
    fn numbered(&mut self, keyword: &[u8]) -> Option<(u32, u16)> {
        let start = self.pos;
        let found = (|| {
            let num = u32::try_from(self.digits()?).ok()?;
            self.skip_space();
            let generation = u16::try_from(self.digits()?).ok()?;
            self.skip_space();
            self.eat_keyword(keyword).then_some((num, generation))
        })();
        if found.is_none() {
            self.pos = start;
        }
        found
    }

    fn value(&mut self, depth: usize) -> Parsed<Value> {
        if depth > MAX_DEPTH {
            return Err("objects are nested too deeply");
        }
        self.values_left = self
            .values_left
            .checked_sub(1)
            .ok_or("document holds too many values")?;
        self.skip_space();
        match self.peek().ok_or("unexpected end of data")? {
            b'/' => self.name().map(Value::Name),
            b'(' => self.literal_string().map(Value::Text),
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_space();
                    if self.eat(b"]") {
                        return Ok(Value::Array(items));
                    }
                    items.push(self.value(depth + 1)?);
                }
            }
            b'<' if self.eat(b"<<") => {
                let mut entries = HashMap::new();
                loop {
                    self.skip_space();
                    if self.eat(b">>") {
                        return Ok(Value::Dict(Dict(entries)));
                    }
                    let key = self.name()?;
                    entries.insert(key, self.value(depth + 1)?);
                }
            }
            b'<' => self.hex_string().map(Value::Text),
            b'0'..=b'9' | b'+' | b'-' | b'.' => self.number(),
            _ if self.eat_keyword(b"true") => Ok(Value::Bool(true)),
            _ if self.eat_keyword(b"false") => Ok(Value::Bool(false)),
            _ if self.eat_keyword(b"null") => Ok(Value::Null),
            _ => Err("unexpected token"),
        }
    }

    fn number(&mut self) -> Parsed<Value> {
        // A reference is two short integers, so the lookahead stays bounded.
        if self.peek().is_some_and(|b| b.is_ascii_digit())
            && let Some((num, _)) = self.numbered(b"R")
        {
            return Ok(Value::Ref(num));
        }
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.'))
        {
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "bad number")?;
        Ok(text.parse().map_or(Value::Real, Value::Int))
    }

    fn name(&mut self) -> Parsed<Vec<u8>> {
        if !self.eat(b"/") {
            return Err("expected a name");
        }
        let mut name = Vec::new();
        while let Some(b) = self.peek().filter(|&b| !is_delimiter(b)) {
            self.pos += 1;
            let escape = (b == b'#')
                .then(|| self.bytes.get(self.pos..self.pos + 2))
                .flatten()
                .and_then(|pair| Some(hex_digit(pair[0])? << 4 | hex_digit(pair[1])?));
            if escape.is_some() {
                self.pos += 2;
            }
            name.push(escape.unwrap_or(b));
        }
        Ok(name)
    }

    fn hex_string(&mut self) -> Parsed<Vec<u8>> {
        self.pos += 1;
        let mut digits = Vec::new();
        loop {
            let b = self.peek().ok_or("unterminated string")?;
            self.pos += 1;
            if b == b'>' {
                break;
            }
            digits.extend(hex_digit(b));
        }
        Ok(digits
            .chunks(2)
            .map(|pair| pair[0] << 4 | pair.get(1).copied().unwrap_or(0))
            .collect())
    }

    fn literal_string(&mut self) -> Parsed<Vec<u8>> {
        self.pos += 1;
        let mut text = Vec::new();
        let mut open = 1usize;
        loop {
            let b = self.peek().ok_or("unterminated string")?;
            self.pos += 1;
            match b {
                b'(' => open += 1,
                b')' => {
                    open -= 1;
                    if open == 0 {
                        return Ok(text);
                    }
                }
                b'\\' => {
                    self.string_escape(&mut text)?;
                    continue;
                }
                b'\r' => {
                    self.eat(b"\n");
                    text.push(b'\n');
                    continue;
                }
                _ => {}
            }
            text.push(b);
        }
    }

    fn string_escape(&mut self, text: &mut Vec<u8>) -> Parsed<()> {
        let b = self.peek().ok_or("unterminated string")?;
        self.pos += 1;
        text.push(match b {
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'b' => 0x08,
            b'f' => 0x0c,
            b'\n' => return Ok(()),
            b'\r' => {
                self.eat(b"\n");
                return Ok(());
            }
            b'0'..=b'7' => {
                let mut code = u32::from(b - b'0');
                for _ in 0..2 {
                    let Some(next) = self.peek().filter(|b| (b'0'..=b'7').contains(b)) else {
                        break;
                    };
                    code = code * 8 + u32::from(next - b'0');
                    self.pos += 1;
                }
                (code & 0xff) as u8
            }
            other => other,
        });
        Ok(())
    }
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

struct ObjectStream {
    num: u32,
    generation: u16,
    /// Where its dictionary starts; kept parsed, many of them could fill memory.
    dict_start: usize,
    data_start: usize,
    data_end: usize,
}

#[derive(Clone, Copy)]
struct Location {
    /// File position of the definition; an incremental update is appended later.
    rank: usize,
    /// Inflated stream that holds the object, or the file itself.
    stream: Option<usize>,
    start: usize,
}

struct Document<'a> {
    file: &'a [u8],
    objects: HashMap<u32, Location>,
    object_streams: Vec<ObjectStream>,
    inflated: Vec<Vec<u8>>,
    trailer: Dict,
    resolve_left: usize,
    values_left: usize,
}

impl<'a> Document<'a> {
    /// Indexes the file by scanning it once instead of trusting its xref table.
    /// Every branch continues from where the parser stopped, so it stays linear.
    fn scan(file: &'a [u8]) -> Parsed<Self> {
        let mut document = Self {
            file,
            objects: HashMap::new(),
            object_streams: Vec::new(),
            inflated: Vec::new(),
            trailer: Dict::default(),
            resolve_left: MAX_RESOLVED_BYTES,
            values_left: MAX_RESOLVED_VALUES,
        };
        let mut pos = 0;
        while pos < file.len() {
            let mut parser = Parser::new(file, pos, MAX_VALUES_PER_OBJECT);
            let at_token = pos == 0 || is_delimiter(file[pos - 1]);
            match file[pos] {
                b'%' => parser.skip_space(),
                b'0'..=b'9' if at_token => match parser.numbered(b"obj") {
                    Some(id) => document.index_object(&mut parser, id)?,
                    None => {
                        parser.digits();
                    }
                },
                b't' if at_token && parser.eat_keyword(b"trailer") => {
                    if let Ok(Value::Dict(dict)) = parser.value(0) {
                        document.adopt_trailer(dict);
                    }
                }
                _ => {}
            }
            pos = parser.pos.max(pos + 1);
        }
        if document.trailer.has("Root") {
            Ok(document)
        } else {
            Err("no trailer names a document catalog")
        }
    }

    fn adopt_trailer(&mut self, dict: Dict) {
        if dict.has("Root") {
            self.trailer = dict;
        }
    }

    fn index_object(
        &mut self,
        parser: &mut Parser<'a>,
        (num, generation): (u32, u16),
    ) -> Parsed<()> {
        let start = parser.pos;
        // A damaged object is skipped; it only matters if the page tree needs it.
        let Ok(value) = parser.value(0) else {
            return Ok(());
        };
        self.add_object(
            num,
            Location {
                rank: start,
                stream: None,
                start,
            },
        )?;
        let Value::Dict(dict) = value else {
            return Ok(());
        };
        parser.skip_space();
        if !parser.eat(b"stream") {
            return Ok(());
        }
        let _ = parser.eat(b"\r\n") || parser.eat(b"\n") || parser.eat(b"\r");
        let data_start = parser.pos;
        let data_end = self.stream_end(&dict, data_start);
        parser.pos = data_end;
        if dict.is_type("XRef") {
            self.adopt_trailer(dict);
        } else if dict.is_type("ObjStm") {
            self.object_streams.push(ObjectStream {
                num,
                generation,
                dict_start: start,
                data_start,
                data_end,
            });
        }
        Ok(())
    }

    /// Trusts a direct `/Length` only when `endstream` follows it.
    fn stream_end(&self, dict: &Dict, data_start: usize) -> usize {
        if let Value::Int(length) = dict.get("Length")
            && let Some(end) = usize::try_from(length)
                .ok()
                .and_then(|length| data_start.checked_add(length))
                .filter(|&end| end <= self.file.len())
        {
            let tail = &self.file[end..];
            let breaks = tail.iter().take(2).take_while(|&&b| is_space(b)).count();
            if tail[breaks..].starts_with(b"endstream") {
                return end;
            }
        }
        let Some(mut end) = find(self.file, data_start, b"endstream") else {
            return self.file.len();
        };
        if end > data_start && self.file[end - 1] == b'\n' {
            end -= 1;
        }
        if end > data_start && self.file[end - 1] == b'\r' {
            end -= 1;
        }
        end
    }

    fn add_object(&mut self, num: u32, location: Location) -> Parsed<()> {
        if self.objects.len() >= MAX_OBJECTS {
            return Err("document holds too many objects");
        }
        let current = self.objects.entry(num).or_insert(location);
        if location.rank > current.rank {
            *current = location;
        }
        Ok(())
    }

    fn load_object_streams(&mut self) -> Parsed<()> {
        // Even without object streams, a document that needs a password is refused.
        let cipher = match self.trailer.get("Encrypt") {
            Value::Null => None,
            encrypt => {
                let Value::Dict(dict) = self.resolve(encrypt)? else {
                    return Err("encryption dictionary is missing");
                };
                Some(StreamCipher::unlock_without_password(self, &dict)?)
            }
        };
        let mut inflate_left = MAX_INFLATED_BYTES;
        for stream in std::mem::take(&mut self.object_streams) {
            let raw = &self.file[stream.data_start..stream.data_end];
            let plain;
            let raw = match &cipher {
                Some(cipher) => {
                    plain = cipher.decrypt(raw, stream.num, stream.generation)?;
                    plain.as_slice()
                }
                None => raw,
            };
            let Value::Dict(dict) =
                Parser::new(self.file, stream.dict_start, MAX_VALUES_PER_OBJECT).value(0)?
            else {
                return Err("object stream header is invalid");
            };
            let data = self.decode(&dict, raw, inflate_left)?;
            inflate_left -= data.len();
            self.index_members(&dict, stream.data_start, data)?;
        }
        Ok(())
    }

    fn decode(&mut self, dict: &Dict, raw: &[u8], limit: usize) -> Parsed<Vec<u8>> {
        let filter = match self.resolve(dict.get("Filter"))? {
            Value::Array(mut filters) if filters.len() == 1 => self.resolve(filters.remove(0))?,
            other => other,
        };
        let has_predictor = match self.resolve(dict.get("DecodeParms"))? {
            Value::Null => false,
            Value::Dict(params) => !matches!(params.get("Predictor"), Value::Null | Value::Int(1)),
            _ => true,
        };
        match filter {
            Value::Null if raw.len() <= limit => Ok(raw.to_vec()),
            Value::Name(name) if !has_predictor && (name == b"FlateDecode" || name == b"Fl") => {
                inflate(raw, limit)
            }
            Value::Null => Err("object streams are too large"),
            _ => Err("object stream uses an unsupported filter"),
        }
    }

    fn index_members(&mut self, dict: &Dict, rank: usize, data: Vec<u8>) -> Parsed<()> {
        let (Value::Int(count), Value::Int(first)) = (
            self.resolve(dict.get("N"))?,
            self.resolve(dict.get("First"))?,
        ) else {
            return Err("object stream header is invalid");
        };
        let first = usize::try_from(first).map_err(|_| "object stream header is invalid")?;
        let index = self.inflated.len();
        let mut header = Parser::new(&data, 0, 0);
        for _ in 0..count {
            header.skip_space();
            let num = header.digits();
            header.skip_space();
            let (Some(num), Some(offset)) = (num, header.digits()) else {
                break;
            };
            let num = u32::try_from(num).map_err(|_| "object stream header is invalid")?;
            let start = usize::try_from(offset)
                .ok()
                .and_then(|offset| first.checked_add(offset))
                .filter(|&start| start < data.len())
                .ok_or("object stream member is out of bounds")?;
            self.add_object(
                num,
                Location {
                    rank,
                    stream: Some(index),
                    start,
                },
            )?;
        }
        self.inflated.push(data);
        Ok(())
    }

    fn resolve(&mut self, mut value: Value) -> Parsed<Value> {
        for _ in 0..MAX_REFERENCE_HOPS {
            let Value::Ref(num) = value else {
                return Ok(value);
            };
            let Some(location) = self.objects.get(&num).copied() else {
                return Ok(Value::Null);
            };
            let source = match location.stream {
                Some(index) => self.inflated[index].as_slice(),
                None => self.file,
            };
            let end = source.len().min(location.start + self.resolve_left);
            let values = self.values_left.min(MAX_VALUES_PER_OBJECT);
            let mut parser = Parser::new(&source[..end], location.start, values);
            let parsed = parser.value(0);
            self.resolve_left -= parser.pos - location.start;
            self.values_left -= values - parser.values_left;
            value = parsed?;
        }
        Err("reference chain is too long")
    }

    fn resolve_dict(&mut self, value: Value, missing: &'static str) -> Parsed<Dict> {
        match self.resolve(value)? {
            Value::Dict(dict) => Ok(dict),
            _ => Err(missing),
        }
    }

    /// Counts real page leaves instead of trusting `/Count`: Textract bills and
    /// refuses by the pages that exist.
    fn count_leaves(&mut self) -> Parsed<usize> {
        let catalog = self.resolve_dict(self.trailer.get("Root"), "document catalog is missing")?;
        let root = self.resolve_dict(catalog.get("Pages"), "page tree is missing")?;
        let declared_empty = self.resolve(root.get("Count"))? == Value::Int(0);
        let mut visited = HashSet::new();
        if let Value::Ref(num) = catalog.get("Pages") {
            visited.insert(num);
        }
        let mut leaves = 0;
        let mut pending = vec![Value::Dict(root)];
        while let Some(node) = pending.pop() {
            if let Value::Ref(num) = node
                && !visited.insert(num)
            {
                return Err("page tree is circular");
            }
            let node = self.resolve_dict(node, "page tree points to a missing page")?;
            let kind = self.resolve(node.get("Type"))?;
            if !node.has("Kids") || kind == Value::Name(b"Page".to_vec()) {
                leaves += 1;
                if leaves > 1 {
                    return Ok(leaves);
                }
                continue;
            }
            let Value::Array(kids) = self.resolve(node.get("Kids"))? else {
                return Err("page tree node has no kids");
            };
            if !kids
                .iter()
                .all(|kid| matches!(kid, Value::Ref(_) | Value::Dict(_)))
            {
                return Err("page tree kid is not a page");
            }
            pending.extend(kids);
        }
        if leaves == 0 && !declared_empty {
            return Err("page tree yields no page");
        }
        Ok(leaves)
    }
}

/// Keeps what was inflated before a damaged tail, as pdfjs does.
fn inflate(raw: &[u8], limit: usize) -> Parsed<Vec<u8>> {
    use miniz_oxide::inflate::{TINFLStatus, decompress_to_vec_zlib_with_limit};
    match decompress_to_vec_zlib_with_limit(raw, limit) {
        Ok(data) => Ok(data),
        Err(err) if err.status == TINFLStatus::HasMoreOutput => Err("object streams are too large"),
        Err(err) => Ok(err.output),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum CipherKind {
    None,
    Rc4,
    Aes128,
    Aes256,
}

/// Standard security handler opened with the empty user password, the only
/// case pdfjs reads without asking for one.
struct StreamCipher {
    key: Vec<u8>,
    kind: CipherKind,
}

impl StreamCipher {
    fn unlock_without_password(document: &mut Document, dict: &Dict) -> Parsed<Self> {
        const NEEDS_PASSWORD: &str = "document needs a password";
        const MALFORMED: &str = "encryption dictionary is invalid";
        let mut field = |key: &str| document.resolve(dict.get(key));
        if field("Filter")? != Value::Name(b"Standard".to_vec()) {
            return Err("unknown encryption method");
        }
        let Value::Int(version @ (1 | 2 | 4 | 5)) = field("V")? else {
            return Err("unsupported encryption algorithm");
        };
        let (Value::Int(revision), Value::Int(permissions)) = (field("R")?, field("P")?) else {
            return Err(MALFORMED);
        };
        let (Value::Text(owner), Value::Text(user)) = (field("O")?, field("U")?) else {
            return Err(MALFORMED);
        };
        let declared_length = field("Length")?;
        let encrypts_metadata = field("EncryptMetadata")? != Value::Bool(false);

        let mut kind = CipherKind::Rc4;
        let mut filter_length = Value::Null;
        if version >= 4 {
            let filters = field("CF")?;
            let chosen = field("StmF")?;
            kind = CipherKind::None;
            if let (Value::Dict(filters), Value::Name(name)) = (filters, chosen)
                && let Some(filter) = filters.0.get(&name)
                && let Value::Dict(filter) = document.resolve(filter.clone())?
            {
                filter_length = document.resolve(filter.get("Length"))?;
                kind = match document.resolve(filter.get("CFM"))? {
                    Value::Null => CipherKind::None,
                    Value::Name(method) => match method.as_slice() {
                        b"None" => CipherKind::None,
                        _ if version == 5 => CipherKind::Aes256,
                        b"AESV3" => CipherKind::Aes256,
                        b"AESV2" => CipherKind::Aes128,
                        b"V2" => CipherKind::Rc4,
                        _ => return Err("unknown crypto method"),
                    },
                    _ => return Err(MALFORMED),
                };
            }
        }

        if version == 5 {
            let Value::Text(wrapped_key) = document.resolve(dict.get("UE"))? else {
                return Err(MALFORMED);
            };
            if user.len() < 48 || wrapped_key.len() < 32 {
                return Err(MALFORMED);
            }
            if aes256_password_hash(&user[32..40], revision)[..] != user[..32] {
                return Err(NEEDS_PASSWORD);
            }
            let wrapping_key = aes256_password_hash(&user[40..48], revision);
            let key = cbc::Decryptor::<aes::Aes256>::new_from_slices(&wrapping_key, &[0; 16])
                .map_err(|_| MALFORMED)?
                .decrypt_padded_vec_mut::<NoPadding>(&wrapped_key[..32])
                .map_err(|_| MALFORMED)?;
            return Ok(Self { key, kind });
        }

        let bits = match (declared_length, filter_length) {
            (Value::Int(bits), _) if bits != 0 => bits,
            _ if version <= 2 => 40,
            // Crypt filters give the length in bytes or in bits.
            (_, Value::Int(length)) if length > 0 => {
                if length < 40 {
                    length * 8
                } else {
                    length
                }
            }
            _ => 128,
        };
        let key_length = usize::try_from(bits / 8).map_err(|_| MALFORMED)?;
        if bits % 8 != 0 || !(5..=16).contains(&key_length) {
            return Err(MALFORMED);
        }
        let file_id = match document.resolve(document.trailer.get("ID"))? {
            Value::Array(ids) => match ids.into_iter().next() {
                Some(Value::Text(id)) => id,
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };

        let mut hash = Md5::new()
            .chain_update(PASSWORD_PADDING)
            .chain_update(&owner[..owner.len().min(32)])
            .chain_update((permissions as u32).to_le_bytes())
            .chain_update(&file_id);
        if revision >= 4 && !encrypts_metadata {
            hash.update([0xff; 4]);
        }
        let mut digest = hash.finalize();
        if revision >= 3 {
            for _ in 0..50 {
                digest = Md5::digest(&digest[..key_length]);
            }
        }
        let mut key = digest[..key_length].to_vec();

        let check = if revision >= 3 {
            let seed = Md5::new()
                .chain_update(PASSWORD_PADDING)
                .chain_update(&file_id)
                .finalize();
            (0..20u8).fold(seed.to_vec(), |data, round| {
                let round_key: Vec<u8> = key.iter().map(|b| b ^ round).collect();
                rc4(&round_key, &data)
            })
        } else {
            rc4(&key, &PASSWORD_PADDING)
        };
        if !user.starts_with(&check) {
            return Err(NEEDS_PASSWORD);
        }
        if version == 4 {
            key.resize(16, 0);
        }
        Ok(Self { key, kind })
    }

    fn decrypt(&self, data: &[u8], num: u32, generation: u16) -> Parsed<Vec<u8>> {
        let object_key = || {
            let mut hash = Md5::new()
                .chain_update(&self.key)
                .chain_update(&num.to_le_bytes()[..3])
                .chain_update(generation.to_le_bytes());
            if self.kind == CipherKind::Aes128 {
                hash.update(b"sAlT");
            }
            hash.finalize()[..(self.key.len() + 5).min(16)].to_vec()
        };
        match self.kind {
            CipherKind::None => Ok(data.to_vec()),
            CipherKind::Rc4 => Ok(rc4(&object_key(), data)),
            CipherKind::Aes128 => decrypt_aes::<cbc::Decryptor<aes::Aes128>>(&object_key(), data),
            CipherKind::Aes256 => decrypt_aes::<cbc::Decryptor<aes::Aes256>>(&self.key, data),
        }
    }
}

fn decrypt_aes<D: BlockDecryptMut + KeyIvInit>(key: &[u8], data: &[u8]) -> Parsed<Vec<u8>> {
    const DAMAGED: &str = "encrypted object stream is damaged";
    let (iv, body) = data.split_at_checked(16).ok_or(DAMAGED)?;
    D::new_from_slices(key, iv)
        .map_err(|_| DAMAGED)?
        .decrypt_padded_vec_mut::<Pkcs7>(&body[..body.len() / 16 * 16])
        .map_err(|_| DAMAGED)
}

/// Hash of the empty password for 256-bit encryption (ISO 32000-2, algorithm 2.B).
fn aes256_password_hash(salt: &[u8], revision: i64) -> [u8; 32] {
    let mut key = Sha256::digest(salt).to_vec();
    let rounds = if revision >= 6 { 1..i32::MAX } else { 1..1 };
    for round in rounds {
        let mut block = key.repeat(64);
        let length = block.len();
        // 64 repetitions of 32, 48 or 64 bytes always fill whole AES blocks.
        let encrypted = cbc::Encryptor::<aes::Aes128>::new(key[..16].into(), key[16..32].into())
            .encrypt_padded_mut::<NoPadding>(&mut block, length)
            .unwrap_or_default();
        let remainder = encrypted[..16].iter().map(|&b| u32::from(b)).sum::<u32>() % 3;
        key = match remainder {
            0 => Sha256::digest(encrypted).to_vec(),
            1 => Sha384::digest(encrypted).to_vec(),
            _ => Sha512::digest(encrypted).to_vec(),
        };
        let last = encrypted.last().copied().map_or(0, i32::from);
        if round >= 64 && last <= round - 32 {
            break;
        }
    }
    let mut hash = [0; 32];
    hash.copy_from_slice(&key[..32]);
    hash
}

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut state: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(state[i]).wrapping_add(key[i % key.len()]);
        state.swap(i, usize::from(j));
    }
    let (mut i, mut j) = (0u8, 0u8);
    data.iter()
        .map(|byte| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(state[usize::from(i)]);
            state.swap(usize::from(i), usize::from(j));
            let index = state[usize::from(i)].wrapping_add(state[usize::from(j)]);
            byte ^ state[usize::from(index)]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn check(bytes: &[u8]) -> Option<String> {
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        assert_single_page_pdf(&encoded)
            .err()
            .and_then(|err| err.error_code)
    }

    macro_rules! fixture {
        ($name:literal) => {
            (
                $name,
                include_bytes!(concat!("../../tests/fixtures/pdf/", $name, ".pdf")).as_slice(),
            )
        };
    }

    // qpdf wrote these files and pdfjs gave each expected answer.
    #[test]
    fn compressed_and_encrypted_documents_are_counted_like_pdfjs() {
        const INVALID: Option<&str> = Some("AI_VISION_PDF_INVALID");
        const PAGE_LIMIT: Option<&str> = Some("AI_VISION_PDF_PAGE_LIMIT");
        let mut wrong = Vec::new();
        for ((name, bytes), expected) in [
            (fixture!("objstm-one-page"), None),
            (fixture!("linearized"), None),
            (fixture!("objstm-two-pages"), PAGE_LIMIT),
            (fixture!("encrypted-rc4-40"), None),
            (fixture!("encrypted-rc4-128"), None),
            (fixture!("encrypted-aes-128"), None),
            (fixture!("encrypted-aes-256-r5"), None),
            (fixture!("encrypted-aes-256"), None),
            (fixture!("encrypted-two-pages"), PAGE_LIMIT),
            (fixture!("encrypted-user-password"), INVALID),
            (fixture!("encrypted-user-password-rc4"), INVALID),
        ] {
            let got = check(bytes);
            if got.as_deref() != expected {
                wrong.push(format!("{name}: {got:?}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    fn deflated(data: &[u8]) -> Vec<u8> {
        miniz_oxide::deflate::compress_to_vec_zlib(data, 6)
    }

    fn object_stream(num: u32, members: &[(u32, &str)], pad: usize) -> Vec<u8> {
        let (mut header, mut body) = (String::new(), String::new());
        for (member, text) in members {
            header += &format!("{member} {} ", body.len());
            body += &format!("{text} ");
        }
        let first = header.len();
        let mut plain = (header + &body).into_bytes();
        plain.resize(plain.len() + pad, b' ');
        let data = deflated(&plain);
        let mut object = format!(
            "{num} 0 obj\n<</Type/ObjStm/N {}/First {first}/Filter/FlateDecode/Length {}>>stream\n",
            members.len(),
            data.len()
        )
        .into_bytes();
        object.extend(data);
        object.extend(b"\nendstream\nendobj\n");
        object
    }

    const TRAILER: &[u8] = b"trailer<</Root 1 0 R>>\n%%EOF\n";
    const ONE_PAGE: [(u32, &str); 3] = [
        (1, "<</Type/Catalog/Pages 2 0 R>>"),
        (2, "<</Type/Pages/Count 1/Kids[3 0 R]>>"),
        (3, "<</Type/Page/Parent 2 0 R>>"),
    ];

    fn pdf(parts: &[&[u8]]) -> Vec<u8> {
        [b"%PDF-1.7\n".as_slice(), &parts.concat(), TRAILER].concat()
    }

    #[test]
    fn later_revisions_replace_earlier_objects() {
        let original = object_stream(9, &ONE_PAGE, 0);
        assert_eq!(check(&pdf(&[&original])), None);

        // Signing rewrites the page in an appended revision.
        let signed = b"3 0 obj<</Type/Page/Annots[4 0 R]>>endobj\n";
        assert_eq!(check(&pdf(&[&original, TRAILER, signed])), None);

        let second_page = object_stream(
            10,
            &[
                (2, "<</Type/Pages/Count 2/Kids[3 0 R 4 0 R]>>"),
                (4, "<</Type/Page>>"),
            ],
            0,
        );
        let grown = pdf(&[&original, TRAILER, &second_page]);
        assert_eq!(check(&grown).as_deref(), Some("AI_VISION_PDF_PAGE_LIMIT"));
        // A deleted page stays in the file but leaves the tree.
        let shrunk = b"2 0 obj<</Type/Pages/Count 1/Kids[3 0 R]>>endobj\n";
        let shrunk = pdf(&[&original, TRAILER, &second_page, TRAILER, shrunk]);
        assert_eq!(check(&shrunk), None);
    }

    #[test]
    fn attached_documents_and_false_counts_do_not_change_the_answer() {
        let plain = |pages: &str| {
            format!("1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj{pages}endobj\n3 0 obj<</Type/Page>>endobj\n4 0 obj<</Type/Page>>endobj\n").into_bytes()
        };
        let attachment = pdf(&[&plain("<</Count 2/Kids[3 0 R 4 0 R]>>")]);
        let mut attached = format!("8 0 obj<</Length {}>>stream\n", attachment.len()).into_bytes();
        attached.extend(&attachment);
        attached.extend(b"\nendstream endobj\n");
        let one = plain("<</Count 1/Kids[3 0 R]>>");
        assert_eq!(check(&pdf(&[&one, &attached])), None);

        for (pages, code) in [
            ("<</Count 1/Kids[3 0 R 4 0 R]>>", "AI_VISION_PDF_PAGE_LIMIT"),
            ("<</Count 0/Kids[]>>", "AI_VISION_PDF_PAGE_LIMIT"),
            ("<</Count 1/Kids[]>>", "AI_VISION_PDF_INVALID"),
            ("<</Count 1/Kids[2 0 R]>>", "AI_VISION_PDF_INVALID"),
            ("<</Count 1/Kids[7 0 R]>>", "AI_VISION_PDF_INVALID"),
        ] {
            let got = check(&pdf(&[&plain(pages)]));
            assert_eq!(got.as_deref(), Some(code), "{pages}");
        }
        for fake in [
            b"%PDF-1.7".as_slice(),
            b"%PDF-1.4\n/Type /Page\n%%EOF",
            b"not a pdf",
        ] {
            assert_eq!(check(fake).as_deref(), Some("AI_VISION_PDF_INVALID"));
        }
    }

    #[test]
    fn hostile_documents_are_refused_within_bounds() {
        let started = std::time::Instant::now();
        let one_page = object_stream(9, &ONE_PAGE, 0);
        // Each stream passes alone; together they inflate past the limit.
        let bomb = object_stream(10, &[], 24 * 1024 * 1024);
        assert_eq!(check(&pdf(&[&one_page, &bomb, &bomb])), None);
        let nested = [b"1 0 obj".as_slice(), &b"[".repeat(200_000)].concat();
        let members: Vec<(u32, &str)> = (0..300_000).map(|num| (num, "")).collect();
        for hostile in [
            pdf(&[&one_page, &bomb, &bomb, &bomb]),
            pdf(&[&object_stream(9, &members, 1)]),
            pdf(&[&nested]),
            pdf(&[&b"1 0 obj\n".repeat(100_000)]),
            pdf(&[&b"1 0 obj<<>>stream\n".repeat(50_000)]),
            pdf(&[&b"1 0 obj(".repeat(50_000)]),
            pdf(&[&b"1 0 obj 1 0 R endobj\n".repeat(50_000)]),
        ] {
            assert_eq!(check(&hostile).as_deref(), Some("AI_VISION_PDF_INVALID"));
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(60));
    }

    #[test]
    fn chained_page_tree_nodes_share_one_memory_bound() {
        // Every node queues many kids and resolves the last one first.
        let chained = |filler: &str| {
            let filler = filler.repeat(50_000);
            let nodes: Vec<String> = (2..102u32)
                .map(|num| format!("<</Kids[{filler}{} 0 R]>>", num + 1))
                .collect();
            let mut members = vec![(1, "<</Type/Catalog/Pages 2 0 R>>")];
            members.extend((2u32..).zip(nodes.iter().map(String::as_str)));
            pdf(&[&object_stream(9, &members, 0)])
        };
        assert_eq!(
            count_pages(&chained("0 ")),
            Err("page tree kid is not a page")
        );
        assert_eq!(
            count_pages(&chained("3 0 R ")),
            Err("document holds too many values")
        );
        assert_eq!(
            count_pages(&chained("<<>>")),
            Err("document holds too many values")
        );
    }
}
