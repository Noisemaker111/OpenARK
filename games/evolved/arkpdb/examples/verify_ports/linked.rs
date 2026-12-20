//! Validate the linker's output without loading the image. Only a direct
//! rel32 operand can change, and only to the export for that exact RVA.
use object::{Architecture, BinaryFormat, Object, ObjectSection, SectionKind};
use std::collections::HashMap;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) struct Image<'a> {
    text: Vec<(u64, &'a [u8])>,
    exports: HashMap<String, u64>,
    targets: HashMap<String, u64>,
}

impl<'a> Image<'a> {
    pub(super) fn parse(bytes: &'a [u8]) -> Result<Self> {
        let file = object::File::parse(bytes)?;
        if file.format() != BinaryFormat::Pe
            || file.architecture() != Architecture::X86_64
            || !file.imports()?.is_empty()
        {
            return Err("expected a standalone x64 PE".into());
        }
        let mut exports = HashMap::new();
        let mut targets = HashMap::new();
        for export in file.exports()? {
            let name = std::str::from_utf8(export.name())?;
            let rva = name
                .strip_prefix("port_")
                .or_else(|| name.strip_prefix("flow_"))
                .and_then(|s| s.split_once('_'))
                .ok_or("unknown linked export")?
                .0;
            if targets.insert(rva.to_owned(), export.address()).is_some() {
                return Err("duplicate linked RVA".into());
            }
            exports.insert(name.to_owned(), export.address());
        }
        let mut text = Vec::new();
        for section in file.sections().filter(|s| s.kind() == SectionKind::Text) {
            text.push((section.address(), section.data()?));
        }
        Ok(Self { text, exports, targets })
    }

    pub(super) fn check(&self, name: &str, body: &[u8], reloc: &HashMap<usize, String>) -> Result<()> {
        let address = *self.exports.get(name).ok_or("missing linked export")?;
        let mut expected = body.to_vec();
        for (&pos, label) in reloc {
            let rva = label
                .strip_prefix("dep_")
                .and_then(|s| s.split_once('_'))
                .ok_or("invalid call label")?
                .0;
            let target = *self.targets.get(rva).ok_or("unresolved call after linking")?;
            let displacement = i32::try_from(i128::from(target) - i128::from(address) - pos as i128 - 4)?;
            expected
                .get_mut(pos..pos + 4)
                .ok_or("invalid relocation")?
                .copy_from_slice(&displacement.to_le_bytes());
        }
        let actual = self.text.iter().find_map(|(base, data)| {
            let start = address.checked_sub(*base)? as usize;
            data.get(start..)?.get(..expected.len())
        });
        if actual != Some(expected.as_slice()) {
            return Err(format!("linked bytes differ for {name}").into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrong_binding_fails_even_if_the_opcode_is_right() {
        let mut image = Image {
            text: vec![(100, &[0xe8, 5, 0, 0, 0])],
            exports: HashMap::from([("caller".to_owned(), 100)]),
            targets: HashMap::from([("abc".to_owned(), 110)]),
        };
        let code = [0xe8, 0, 0, 0, 0];
        let reloc = HashMap::from([(1, "dep_abc_8_0".to_owned())]);
        image.check("caller", &code, &reloc).unwrap();
        image.targets.insert("abc".to_owned(), 120);
        assert!(image.check("caller", &code, &reloc).is_err());
    }
}
