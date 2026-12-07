/// Undo lunify mythroad-2's byte -> Latin-1 char -> UTF-8 string expansion.
/// Apply only to freshly unified chunks, never to runtime Lua strings: GBK can
/// itself contain valid UTF-8 byte sequences, and UCS-2 contains embedded NULs.
/// Walk the Lua 5.1 structure so instruction/number bytes are never rewritten.
pub(super) fn restore_unified_string_bytes(chunk: &[u8]) -> Result<Vec<u8>, String> {
    struct Reader<'a> {
        input: &'a [u8],
        output: Vec<u8>,
        offset: usize,
        little: bool,
        int: usize,
        size: usize,
        instruction: usize,
        number: usize,
    }
    impl Reader<'_> {
        fn take(&mut self, len: usize) -> Result<&[u8], String> {
            let end = self.offset.checked_add(len).ok_or("chunk length overflow")?;
            let bytes = self.input.get(self.offset..end).ok_or("truncated unified chunk")?;
            self.offset = end;
            Ok(bytes)
        }
        fn copy(&mut self, len: usize) -> Result<(), String> {
            let start = self.offset;
            self.take(len)?;
            self.output.extend_from_slice(&self.input[start..self.offset]);
            Ok(())
        }
        fn count(&mut self, width: usize, copy: bool) -> Result<usize, String> {
            let little = self.little;
            let bytes = self.take(width)?;
            let mut value = 0usize;
            for i in 0..width {
                let byte = bytes[if little { width - 1 - i } else { i }];
                value = value.checked_mul(256).and_then(|v| v.checked_add(byte.into()))
                    .ok_or("chunk count overflow")?;
            }
            // Every counted item occupies at least one byte; reject impossible
            // counts before allocating or iterating over untrusted metadata.
            if value > self.input.len() { return Err("invalid chunk count".into()); }
            if copy {
                self.output.extend_from_slice(&self.input[self.offset-width..self.offset]);
            }
            Ok(value)
        }
        fn string(&mut self) -> Result<(), String> {
            let len = self.count(self.size, false)?;
            let text = std::str::from_utf8(self.take(len)?)
                .map_err(|_| "invalid lunify UTF-8 string")?;
            let bytes: Vec<u8> = text.chars().map(|ch| u8::try_from(u32::from(ch))
                .map_err(|_| "non-byte character in unified string"))
                .collect::<Result<_, _>>()?;
            let len = bytes.len() as u64;
            let encoded = if self.little { len.to_le_bytes() } else { len.to_be_bytes() };
            let range = if self.little { 0..self.size } else { 8-self.size..8 };
            self.output.extend_from_slice(&encoded[range]);
            self.output.extend_from_slice(&bytes);
            Ok(())
        }
        fn array(&mut self, width: usize) -> Result<(), String> {
            let count = self.count(self.int, true)?;
            self.copy(count.checked_mul(width).ok_or("chunk array overflow")?)
        }
        fn function(&mut self, depth: usize) -> Result<(), String> {
            if depth > 200 { return Err("unified chunk nesting limit exceeded".into()); }
            self.string()?; // source filename
            self.copy(self.int * 2 + 4)?; // lines, upvalues, parameters, vararg, stack
            self.array(self.instruction)?;
            let constants = self.count(self.int, true)?;
            for _ in 0..constants {
                let tag = self.input.get(self.offset).copied().ok_or("missing constant tag")?;
                self.copy(1)?;
                match tag {
                    0 => (),
                    1 => self.copy(1)?,
                    3 => self.copy(self.number)?,
                    4 => self.string()?,
                    _ => return Err("invalid unified constant tag".into()),
                }
            }
            let children = self.count(self.int, true)?;
            for _ in 0..children { self.function(depth + 1)?; }
            self.array(self.int)?; // line info
            let locals = self.count(self.int, true)?;
            for _ in 0..locals { self.string()?; self.copy(self.int * 2)?; }
            let upvalues = self.count(self.int, true)?;
            for _ in 0..upvalues { self.string()?; }
            Ok(())
        }
    }
    let header = chunk.get(..12).ok_or("missing unified chunk header")?;
    if &header[..6] != b"\x1bLua\x51\x00" || header[6] > 1
        || !header[7..11].iter().all(|w| matches!(w, 4 | 8)) || header[11] > 1 {
        return Err("unsupported unified chunk format".into());
    }
    let mut reader = Reader {
        input: chunk, output: header.to_vec(), offset: 12, little: header[6] == 1,
        int: header[7].into(), size: header[8].into(),
        instruction: header[9].into(), number: header[10].into(),
    };
    reader.function(0)?;
    if reader.offset != chunk.len() { return Err("trailing unified chunk data".into()); }
    Ok(reader.output)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Build both the expanded and original forms independently. Include every
    // string-bearing field and nested prototypes, not just text constants.
    fn chunk(little: bool, size: usize, expanded: bool, depth: usize) -> Vec<u8> {
        struct Writer { bytes: Vec<u8>, little: bool, size: usize, expanded: bool }
        impl Writer {
            fn integer(&mut self, n: usize, width: usize) {
                let bytes = if self.little { (n as u64).to_le_bytes() } else { (n as u64).to_be_bytes() };
                self.bytes.extend_from_slice(if self.little { &bytes[..width] } else { &bytes[8-width..] });
            }
            fn string(&mut self, raw: &[u8]) {
                let bytes = if self.expanded {
                    raw.iter().map(|&b| char::from(b)).collect::<String>().into_bytes()
                } else { raw.to_vec() };
                self.integer(bytes.len(), self.size);
                self.bytes.extend_from_slice(&bytes);
            }
            fn function(&mut self, depth: usize) {
                self.string(b"source\xff\0");
                self.bytes.extend_from_slice(&[0; 12]);
                self.integer(1, 4);
                self.bytes.extend_from_slice(&[0xc3,0x96,0,0xff]); // opaque instruction
                self.integer(5, 4);
                self.bytes.push(0);
                self.bytes.extend_from_slice(&[1,1]);
                self.bytes.push(3);
                self.bytes.extend_from_slice(&[0xc3,0x96,0xff,0,1,2,3,4]); // opaque number
                self.bytes.push(4);
                // Includes genuine UTF-8 byte sequences, UCS2 and embedded NUL.
                let mut all_bytes: Vec<u8> = (0..=255).collect();
                all_bytes.extend_from_slice("中文".as_bytes());
                all_bytes.push(0);
                self.string(&all_bytes);
                self.bytes.push(4);
                self.string(&[]);
                self.integer(usize::from(depth > 0), 4);
                if depth > 0 { self.function(depth - 1); }
                self.integer(1, 4); self.integer(42, 4);
                self.integer(1, 4); self.string(b"local\x80\0");
                self.integer(0, 4); self.integer(1, 4);
                self.integer(1, 4); self.string(b"upvalue\xfe\0");
            }
        }
        let mut w = Writer {
            bytes: vec![0x1b,b'L',b'u',b'a',0x51,0,u8::from(little),4,size as u8,4,8,0],
            little, size, expanded,
        };
        w.function(depth);
        w.bytes
    }

    #[test]
    fn restores_all_string_fields_without_touching_binary_sections() {
        for little in [false, true] { for size in [4, 8] {
            assert_eq!(restore_unified_string_bytes(&chunk(little, size, true, 2)).unwrap(),
                chunk(little, size, false, 2));
        }}
    }

    #[test]
    fn compiled_lua51_all_bytes_roundtrip_through_lunify() {
        let lua = mlua::Lua::new();
        let mut source = String::from("return '");
        for byte in 0..=255 { source.push_str(&format!("\\{byte:03}")); }
        source.push_str("', '中文'");
        let mut dumped = lua.load(&source).into_function().unwrap().dump(false);
        // Force lunify's serializer rather than its matching-format fast path.
        dumped[5] = 1;
        let unified = lunify::unify(&dumped, &lunify::Format::default(), &Default::default()).unwrap();
        let restored = restore_unified_string_bytes(&unified).unwrap();
        let (all, utf8): (mlua::LuaString, mlua::LuaString) = lua.load(restored).eval().unwrap();
        assert_eq!(&*all.as_bytes(), &(0..=255).collect::<Vec<u8>>());
        assert_eq!(&*utf8.as_bytes(), "中文".as_bytes());
    }

    #[test]
    fn rejects_truncation_invalid_lengths_trailing_bytes_and_deep_nesting() {
        let input = chunk(true, 8, true, 1);
        for end in 0..input.len() {
            assert!(restore_unified_string_bytes(&input[..end]).is_err(), "truncated at {end}");
        }
        let mut bad = input.clone();
        bad[12..20].fill(0xff);
        assert!(restore_unified_string_bytes(&bad).is_err());
        let mut bad = input.clone(); bad.push(0);
        assert!(restore_unified_string_bytes(&bad).is_err());
        let mut bad = input.clone(); bad[8] = 255;
        assert!(restore_unified_string_bytes(&bad).is_err());
        let mut bad = input.clone(); bad[20] = 0xff;
        assert!(restore_unified_string_bytes(&bad).is_err());
        let mut bad = input; bad[20..23].copy_from_slice(&[0xe4,0xb8,0xad]);
        assert!(restore_unified_string_bytes(&bad).is_err());
        assert!(restore_unified_string_bytes(&chunk(true, 8, true, 201)).is_err());
    }
}

