//! ASE FCustomItemData archive operator (Windows server 0x7a2df0).
//! The seven-bit mask selects fields in serialization order. CustomDataBytes
//! is a save field, absent from this network operator. Doubles use bit six.
use crate::bitstream::{BitReader, BitWriter, NetName};
use crate::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomItemData {
    pub name: Option<NetName>,
    pub strings: Vec<String>,
    pub floats: Vec<f32>,
    pub objects: Vec<NetworkGuid>,
    pub classes: Vec<NetworkGuid>,
    pub names: Vec<NetName>,
    pub doubles: Vec<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResourceRequirement {
    pub amount: f32,
    pub class: NetworkGuid,
    pub exact: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomItemFields {
    pub records: Vec<CustomItemData>,
    pub colors: Vec<u32>,
    pub resources: Vec<ResourceRequirement>,
}

fn array<T>(
    r: &mut BitReader<'_>,
    min_bits: usize,
    mut read: impl FnMut(&mut BitReader<'_>) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    let count = r.read_u32()? as usize;
    if count > r.bits_left() / min_bits {
        return Err(format!("custom item count {count} exceeds frame"));
    }
    // Do not reserve memory from a count before validating each record.
    let mut out = Vec::new();
    for _ in 0..count {
        out.push(read(r)?);
    }
    Ok(out)
}

pub(crate) fn read_data(r: &mut BitReader<'_>, pm: &PackageMapClient) -> Result<CustomItemFields, String> {
    if !r.read_bit()? {
        return Ok(CustomItemFields::default());
    }
    let records = array(r, 7, |r| {
        let flags = r.read_u64_bits(7)?;
        let mut data = CustomItemData::default();
        if flags & 1 != 0 {
            data.name = Some(r.read_net_name()?);
        }
        if flags & 2 != 0 {
            data.strings = array(r, 32, |r| r.read_fstring())?;
        }
        if flags & 4 != 0 {
            data.floats = array(r, 32, |r| r.read_f32())?;
        }
        if flags & 8 != 0 {
            data.objects = array(r, 32, |r| pm.read_object_ref(r))?;
        }
        if flags & 16 != 0 {
            data.classes = array(r, 32, |r| pm.read_object_ref(r))?;
        }
        if flags & 32 != 0 {
            data.names = array(r, 1, |r| r.read_net_name())?;
        }
        if flags & 64 != 0 {
            data.doubles = array(r, 64, |r| r.read_f64())?;
        }
        Ok(data)
    })?;
    // FItemNetInfo::NetSerialize 0x7a4abf..0x7a4bd1 shares the presence
    // bit across all three arrays. Only the final count is packed.
    let colors = array(r, 32, |r| r.read_u32())?;
    let n = r.read_int_packed()? as usize;
    if n > r.bits_left() / 34 {
        return Err("resource count exceeds frame".into());
    }
    let mut resources = Vec::new();
    for _ in 0..n {
        // FCraftingResourceRequirement::NetSerialize 0x7a3650, archive bool is 32 bits.
        let amount = crate::replayout::read_default_pack_f32(r, 0.0)?;
        let class = if r.read_bit()? {
            pm.read_object_ref(r)?
        } else {
            NetworkGuid(0)
        };
        let exact = r.read_u32()? != 0;
        resources.push(ResourceRequirement { amount, class, exact });
    }
    Ok(CustomItemFields {
        records,
        colors,
        resources,
    })
}

pub(crate) fn write_data(w: &mut BitWriter, pm: &mut PackageMapClient, cache: &NetGuidCache, data: &CustomItemFields) {
    let CustomItemFields {
        records,
        colors,
        resources,
    } = data;
    let present = !(records.is_empty() && colors.is_empty() && resources.is_empty());
    w.write_bit(present);
    if !present {
        return;
    }
    w.write_u32(records.len() as u32);
    for d in records {
        for present in [
            d.name.is_some(),
            !d.strings.is_empty(),
            !d.floats.is_empty(),
            !d.objects.is_empty(),
            !d.classes.is_empty(),
            !d.names.is_empty(),
            !d.doubles.is_empty(),
        ] {
            w.write_bit(present);
        }
        if let Some(name) = &d.name {
            w.write_net_name(name);
        }
        if !d.strings.is_empty() {
            w.write_u32(d.strings.len() as u32);
            for s in &d.strings {
                w.write_fstring(s);
            }
        }
        if !d.floats.is_empty() {
            w.write_u32(d.floats.len() as u32);
            for &f in &d.floats {
                w.write_f32(f);
            }
        }
        for refs in [&d.objects, &d.classes] {
            if !refs.is_empty() {
                w.write_u32(refs.len() as u32);
                for &g in refs {
                    pm.write_object_ref(w, g, cache);
                }
            }
        }
        if !d.names.is_empty() {
            w.write_u32(d.names.len() as u32);
            for n in &d.names {
                w.write_net_name(n);
            }
        }
        if !d.doubles.is_empty() {
            w.write_u32(d.doubles.len() as u32);
            for &f in &d.doubles {
                w.write_f64(f);
            }
        }
    }
    w.write_u32(colors.len() as u32);
    for &c in colors {
        w.write_u32(c);
    }
    w.write_int_packed(resources.len() as u32);
    for res in resources {
        crate::replayout::write_default_pack_f32(w, res.amount, 0.0);
        w.write_bit(res.class.is_valid());
        if res.class.is_valid() {
            pm.write_object_ref(w, res.class, cache);
        }
        w.write_u32(u32::from(res.exact));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_block_has_three_counts_and_no_alignment_padding() {
        let mut w = BitWriter::new();
        // Independent layout from the original serializer. One floats-only
        // record, then empty color and resource arrays and two trailing flags.
        w.write_bit(true);
        w.write_u32(1);
        w.write_u64_bits(4, 7);
        w.write_u32(1);
        w.write_f32(2.5);
        w.write_u32(0);
        w.write_u8(0);
        let end = w.num_bits();
        w.write_u64_bits(3, 2);
        let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
        let pm = PackageMapClient::new();
        let decoded = read_data(&mut r, &pm).unwrap();
        assert_eq!(decoded.records[0].floats, [2.5]);
        assert_eq!(r.bits_left(), 2);
        for n in 0..end {
            let mut r = BitReader::new(w.as_bytes(), n).unwrap();
            assert!(read_data(&mut r, &pm).is_err(), "truncated at {n}");
        }
        let mut bad = BitWriter::new();
        bad.write_bit(true);
        bad.write_u32(u32::MAX);
        let mut r = BitReader::new(bad.as_bytes(), bad.num_bits()).unwrap();
        assert!(read_data(&mut r, &pm).is_err());
    }

    #[test]
    fn custom_arrays_roundtrip_without_dropping_empty_records() {
        let record = CustomItemData {
            name: Some(NetName::Dynamic {
                name: "Key".into(),
                number: 4,
            }),
            strings: vec!["a, []".into(), "雪".into()],
            floats: vec![1.25, -0.5],
            objects: vec![NetworkGuid(0), NetworkGuid(12)],
            classes: vec![NetworkGuid(15)],
            names: vec![NetName::Hardcoded(5)],
            doubles: vec![1.0000000000000002],
        };
        let resource = ResourceRequirement {
            amount: 4.5,
            class: NetworkGuid(5),
            exact: true,
        };
        for input in [
            CustomItemFields::default(),
            CustomItemFields {
                records: vec![record, Default::default()],
                ..Default::default()
            },
            CustomItemFields {
                colors: vec![0xff441122],
                ..Default::default()
            },
            CustomItemFields {
                resources: vec![resource; 129],
                ..Default::default()
            },
        ] {
            let mut w = BitWriter::new();
            let mut pm = PackageMapClient::new();
            write_data(&mut w, &mut pm, &NetGuidCache::new(), &input);
            let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
            assert_eq!(read_data(&mut r, &pm).unwrap(), input);
            assert_eq!(r.bits_left(), 0);
        }
    }
}
