//! Parsing of GPU performance-counter instance names, e.g.
//! `pid_1234_luid_0x00000000_0x000170F1_phys_0_eng_3_engtype_3D`.

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Instance {
    /// Absent on adapter-level counters.
    pub pid: Option<u32>,
    /// `HHHHHHHH:LLLLLLLL`, matching the Genesis manifest.
    pub luid: String,
}

pub fn parse(name: &str) -> Option<Instance> {
    let parts: Vec<&str> = name.split('_').collect();
    let after = |key: &str| parts.iter().position(|p| p.eq_ignore_ascii_case(key));
    let at = after("luid")?;
    let hex = |s: &str| u32::from_str_radix(s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?, 16).ok();
    let (high, low) = (hex(parts.get(at + 1)?)?, hex(parts.get(at + 2)?)?);
    let pid = match after("pid") {
        Some(i) => Some(parts.get(i + 1)?.parse().ok()?),
        None => None,
    };
    Some(Instance { pid, luid: format!("{high:08X}:{low:08X}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_engine_and_adapter_names() {
        let engine = parse("pid_1234_luid_0x00000000_0x000170F1_phys_0_eng_3_engtype_3D").unwrap();
        assert_eq!(engine, Instance { pid: Some(1234), luid: "00000000:000170F1".into() });
        let memory = parse("pid_88_luid_0x00000000_0x0001A36D_phys_0").unwrap();
        assert_eq!((memory.pid, memory.luid.as_str()), (Some(88), "00000000:0001A36D"));
        let adapter = parse("luid_0x00000000_0x0001B973_phys_0").unwrap();
        assert_eq!(adapter.pid, None);
    }

    #[test]
    fn malformed_names_are_rejected() {
        for bad in ["", "pid_x_luid_0x0_0x1", "pid_1", "luid_0x0", "luid_zz_0x1", "pid_1_luid_1_2"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
