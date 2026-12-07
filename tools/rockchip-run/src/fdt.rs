//! Reads and writes flattened device trees (DTBs), enough to set the few
//! properties a boot loader changes: `/chosen`, `/memory` and a console's
//! rate. The format is the Devicetree Specification's, chapter 5: a header,
//! the memory reservation block, a structure block of tokens and a strings
//! block, all big-endian.

const MAGIC: u32 = 0xD00D_FEED;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;
const HEADER: usize = 40;

type Result<T> = std::result::Result<T, String>;

/// A node: its name (with the unit address), properties and children.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub props: Vec<(String, Vec<u8>)>,
    pub children: Vec<Node>,
}

/// A whole tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fdt {
    /// The memory reservation block's (address, size) pairs.
    pub reserved: Vec<(u64, u64)>,
    pub boot_cpuid: u32,
    pub root: Node,
}

fn be32(data: &[u8], at: usize) -> Result<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
        .ok_or_else(|| format!("DTB truncated at {at:#x}"))
}

fn be64(data: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from(be32(data, at)?) << 32 | u64::from(be32(data, at + 4)?))
}

fn cstr(data: &[u8], at: usize) -> Result<&str> {
    let rest = data.get(at..).ok_or("DTB string out of range")?;
    let len = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or("DTB string not terminated")?;
    std::str::from_utf8(&rest[..len]).map_err(|_| "DTB name is not UTF-8".into())
}

/// A size or offset in a DTB, which has 32-bit fields.
fn u32_of(n: usize) -> u32 {
    u32::try_from(n).expect("a DTB is under 4 GiB")
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

impl Node {
    /// A property's value.
    pub fn prop(&self, name: &str) -> Option<&[u8]> {
        self.props
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_slice())
    }

    /// Sets a property, adding it if missing.
    pub fn set(&mut self, name: &str, value: Vec<u8>) {
        match self.props.iter_mut().find(|(n, _)| n == name) {
            Some(p) => p.1 = value,
            None => self.props.push((name.into(), value)),
        }
    }

    /// The child with this name, added if missing.
    pub fn child(&mut self, name: &str) -> &mut Node {
        let i = if let Some(i) = self.children.iter().position(|c| c.name == name) {
            i
        } else {
            self.children.push(Node {
                name: name.into(),
                ..Node::default()
            });
            self.children.len() - 1
        };
        &mut self.children[i]
    }

    /// Every node in this subtree, depth first, this one included.
    pub fn walk_mut(&mut self, f: &mut dyn FnMut(&mut Node)) {
        f(self);
        for c in &mut self.children {
            c.walk_mut(f);
        }
    }

    /// Whether `compatible` lists `name`.
    pub fn is_compatible(&self, name: &str) -> bool {
        self.prop("compatible")
            .is_some_and(|v| v.split(|&b| b == 0).any(|s| s == name.as_bytes()))
    }
}

/// A string property's value, with its terminating NUL.
pub fn string(s: &str) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    v
}

/// A string property's text, without the NUL.
#[cfg(test)]
pub fn text(value: &[u8]) -> Option<&str> {
    std::str::from_utf8(value.strip_suffix(&[0])?).ok()
}

/// Cells, big-endian.
pub fn cells(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

impl Fdt {
    /// Parses a DTB.
    pub fn parse(data: &[u8]) -> Result<Fdt> {
        if be32(data, 0)? != MAGIC {
            return Err("not a DTB (bad magic)".into());
        }
        let off_struct = be32(data, 8)? as usize;
        let off_strings = be32(data, 12)? as usize;
        let off_rsv = be32(data, 16)? as usize;
        let boot_cpuid = be32(data, 28)?;

        let mut reserved = Vec::new();
        let mut at = off_rsv;
        loop {
            let (addr, size) = (be64(data, at)?, be64(data, at + 8)?);
            at += 16;
            if addr == 0 && size == 0 {
                break;
            }
            reserved.push((addr, size));
        }

        let mut stack: Vec<Node> = Vec::new();
        let mut root = None;
        let mut at = off_struct;
        loop {
            let token = be32(data, at)?;
            at += 4;
            match token {
                BEGIN_NODE => {
                    let name = cstr(data, at)?;
                    at = align4(at + name.len() + 1);
                    stack.push(Node {
                        name: name.into(),
                        ..Node::default()
                    });
                }
                END_NODE => {
                    let node = stack.pop().ok_or("DTB: END_NODE without a node")?;
                    match stack.last_mut() {
                        Some(parent) => parent.children.push(node),
                        None => root = Some(node),
                    }
                }
                PROP => {
                    let len = be32(data, at)? as usize;
                    let name = cstr(data, off_strings + be32(data, at + 4)? as usize)?;
                    let value = data
                        .get(at + 8..at + 8 + len)
                        .ok_or("DTB property out of range")?;
                    at = align4(at + 8 + len);
                    stack
                        .last_mut()
                        .ok_or("DTB: property outside a node")?
                        .props
                        .push((name.into(), value.to_vec()));
                }
                NOP => {}
                END => break,
                t => return Err(format!("DTB: unknown token {t} at {:#x}", at - 4)),
            }
        }
        Ok(Fdt {
            reserved,
            boot_cpuid,
            root: root.ok_or("DTB has no root node")?,
        })
    }

    /// The node at an absolute path such as `/chosen`, added if missing.
    pub fn node(&mut self, path: &str) -> &mut Node {
        path.split('/')
            .filter(|s| !s.is_empty())
            .fold(&mut self.root, |n, name| n.child(name))
    }

    /// Writes the tree as a DTB, version 17.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut strings: Vec<u8> = Vec::new();
        let mut structure: Vec<u8> = Vec::new();
        write_node(&self.root, &mut structure, &mut strings);
        structure.extend_from_slice(&END.to_be_bytes());

        let mut rsv = Vec::new();
        for &(a, s) in self.reserved.iter().chain(&[(0, 0)]) {
            rsv.extend_from_slice(&a.to_be_bytes());
            rsv.extend_from_slice(&s.to_be_bytes());
        }
        // The reservation block must be 8-byte aligned.
        let off_rsv = HEADER;
        let off_struct = off_rsv + rsv.len();
        let off_strings = off_struct + structure.len();
        let total = off_strings + strings.len();
        let header = [
            MAGIC,
            u32_of(total),
            u32_of(off_struct),
            u32_of(off_strings),
            u32_of(off_rsv),
            17,
            16,
            self.boot_cpuid,
            u32_of(strings.len()),
            u32_of(structure.len()),
        ];
        let mut out: Vec<u8> = header.iter().flat_map(|v| v.to_be_bytes()).collect();
        out.extend(rsv);
        out.extend(structure);
        out.extend(strings);
        out
    }
}

fn write_node(node: &Node, out: &mut Vec<u8>, strings: &mut Vec<u8>) {
    out.extend_from_slice(&BEGIN_NODE.to_be_bytes());
    out.extend_from_slice(node.name.as_bytes());
    out.push(0);
    out.resize(align4(out.len()), 0);
    for (name, value) in &node.props {
        let off = find_or_add(strings, name);
        out.extend_from_slice(&PROP.to_be_bytes());
        out.extend_from_slice(&(u32_of(value.len())).to_be_bytes());
        out.extend_from_slice(&(u32_of(off)).to_be_bytes());
        out.extend_from_slice(value);
        out.resize(align4(out.len()), 0);
    }
    for c in &node.children {
        write_node(c, out, strings);
    }
    out.extend_from_slice(&END_NODE.to_be_bytes());
}

/// The offset of `name` in the strings block, appended if not there yet.
fn find_or_add(strings: &mut Vec<u8>, name: &str) -> usize {
    let mut at = 0;
    for s in strings.split(|&b| b == 0) {
        if s == name.as_bytes() {
            return at;
        }
        at += s.len() + 1;
    }
    let off = strings.len();
    strings.extend_from_slice(name.as_bytes());
    strings.push(0);
    off
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Fdt {
        let mut fdt = Fdt {
            reserved: vec![(0x1000, 0x2000)],
            boot_cpuid: 0,
            root: Node::default(),
        };
        fdt.root.set("#address-cells", cells(&[2]));
        fdt.node("/chosen").set("bootargs", string("console=ttyS2"));
        fdt.node("/memory")
            .set("reg", cells(&[0, 0, 0, 0x4000_0000]));
        fdt.node("/soc/uart@1")
            .set("compatible", string("snps,dw-apb-uart"));
        fdt
    }

    #[test]
    fn round_trips() {
        let fdt = sample();
        let bytes = fdt.to_bytes();
        assert_eq!(&bytes[..4], &MAGIC.to_be_bytes());
        assert_eq!(Fdt::parse(&bytes).unwrap(), fdt);
    }

    #[test]
    fn sets_and_adds_properties() {
        let mut fdt = sample();
        fdt.node("/chosen")
            .set("bootargs", string("console=ttyFIQ0,115200"));
        fdt.node("/chosen")
            .set("linux,initrd-start", cells(&[0x0820_0000]));
        let back = Fdt::parse(&fdt.to_bytes()).unwrap();
        let mut back = back;
        let chosen = back.node("/chosen");
        assert_eq!(
            text(chosen.prop("bootargs").unwrap()),
            Some("console=ttyFIQ0,115200")
        );
        assert_eq!(
            chosen.prop("linux,initrd-start"),
            Some(&[8, 0x20, 0, 0][..])
        );
        assert_eq!(chosen.props.len(), 2);
    }

    #[test]
    fn shares_property_names_in_the_strings_block() {
        let mut fdt = sample();
        fdt.node("/a").set("compatible", string("x"));
        let bytes = fdt.to_bytes();
        let strings = &bytes[be32(&bytes, 12).unwrap() as usize..];
        let count = strings
            .split(|&b| b == 0)
            .filter(|s| *s == b"compatible")
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn finds_compatible_nodes() {
        let mut fdt = sample();
        let mut found = Vec::new();
        fdt.root.walk_mut(&mut |n| {
            if n.is_compatible("snps,dw-apb-uart") {
                found.push(n.name.clone());
            }
        });
        assert_eq!(found, ["uart@1"]);
    }

    #[test]
    fn rejects_other_files() {
        assert!(Fdt::parse(&[0; 64]).is_err());
    }
}
