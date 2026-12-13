//! Minimal hand-rolled ZIP writer with mutation knobs for hostile fixtures.
#![allow(dead_code)]

#[derive(Clone)]
pub struct Rec {
    pub name: Vec<u8>,
    pub data: Vec<u8>,
    pub method: u16,
    pub flags_local: u16,
    pub flags_central: u16,
    pub name_central: Option<Vec<u8>>,
    pub method_central: Option<u16>,
    pub csize_central: Option<u32>,
    pub usize_central: Option<u32>,
    pub extra_local: Vec<u8>,
    pub extra_central: Vec<u8>,
    pub external_attr: u32,
    pub made_by: u16,
    pub declared_csize: Option<u32>,
    pub declared_usize: Option<u32>,
    pub lho_override: Option<u32>,
    pub crc: u32,
}

impl Rec {
    pub fn file(name: &str, data: &[u8]) -> Self {
        Self {
            name: name.as_bytes().to_vec(),
            data: data.to_vec(),
            method: 0,
            flags_local: 0,
            flags_central: 0,
            name_central: None,
            method_central: None,
            csize_central: None,
            usize_central: None,
            extra_local: vec![],
            extra_central: vec![],
            external_attr: 0,
            made_by: 20,
            declared_csize: None,
            declared_usize: None,
            lho_override: None,
            crc: 0,
        }
    }
    pub fn dir(name: &str) -> Self {
        Self::file(&format!("{name}/"), b"")
    }
}

fn p16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn p32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

pub struct Built {
    pub bytes: Vec<u8>,
    pub cd_offset: usize,
}

pub fn build(recs: &[Rec]) -> Vec<u8> {
    build_full(recs).bytes
}

pub fn build_full(recs: &[Rec]) -> Built {
    let mut out = Vec::new();
    let mut offsets = Vec::new();
    for r in recs {
        offsets.push(out.len() as u32);
        let cs = r.declared_csize.unwrap_or(r.data.len() as u32);
        let us = r.declared_usize.unwrap_or(r.data.len() as u32);
        p32(&mut out, 0x0403_4b50);
        p16(&mut out, 20);
        p16(&mut out, r.flags_local);
        p16(&mut out, r.method);
        p16(&mut out, 0);
        p16(&mut out, 0x21);
        p32(&mut out, r.crc);
        p32(&mut out, cs);
        p32(&mut out, us);
        p16(&mut out, r.name.len() as u16);
        p16(&mut out, r.extra_local.len() as u16);
        out.extend_from_slice(&r.name);
        out.extend_from_slice(&r.extra_local);
        out.extend_from_slice(&r.data);
    }
    let cd_offset = out.len();
    for (r, off) in recs.iter().zip(&offsets) {
        let cs = r
            .csize_central
            .or(r.declared_csize)
            .unwrap_or(r.data.len() as u32);
        let us = r
            .usize_central
            .or(r.declared_usize)
            .unwrap_or(r.data.len() as u32);
        let name = r.name_central.clone().unwrap_or_else(|| r.name.clone());
        p32(&mut out, 0x0201_4b50);
        p16(&mut out, r.made_by);
        p16(&mut out, 20);
        p16(&mut out, r.flags_central);
        p16(&mut out, r.method_central.unwrap_or(r.method));
        p16(&mut out, 0);
        p16(&mut out, 0x21);
        p32(&mut out, r.crc);
        p32(&mut out, cs);
        p32(&mut out, us);
        p16(&mut out, name.len() as u16);
        p16(&mut out, r.extra_central.len() as u16);
        p16(&mut out, 0);
        p16(&mut out, 0);
        p16(&mut out, 0);
        p32(&mut out, r.external_attr);
        p32(&mut out, r.lho_override.unwrap_or(*off));
        out.extend_from_slice(&name);
        out.extend_from_slice(&r.extra_central);
    }
    let cd_size = out.len() - cd_offset;
    p32(&mut out, 0x0605_4b50);
    p16(&mut out, 0);
    p16(&mut out, 0);
    p16(&mut out, recs.len() as u16);
    p16(&mut out, recs.len() as u16);
    p32(&mut out, cd_size as u32);
    p32(&mut out, cd_offset as u32);
    p16(&mut out, 0);
    Built {
        bytes: out,
        cd_offset,
    }
}

pub fn manifest() -> Rec {
    Rec::file("manifest.json", b"{}")
}
