//! What XPadZap knows about. Only files listed here can be downloaded (the file name carries its own sha256).
pub const BASE: &str = "https://xbaccessories-bhf7bsbfgxdpbrg4.b02.azurefd.net/accessories/FW/";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// The update protocol was captured on this model.
    Verified,
    /// An upgrade has worked on this model once (one controller, one run) but nothing more. Treated like Unverified for
    /// safety (Safe Check and typed confirmation first); it is only worded differently.
    Limited,
    /// Same image container and flash layout as a verified model, but never captured.
    Unverified,
    /// Different flash layout: not understood yet.
    Unsupported,
}

pub struct Fw { pub file: &'static str, pub major: u16, pub minor: u16, pub build: u32 }

/// `downgrade`: going back to an older firmware version has been shown to work on this model. Everything else is refused
/// (the official app refuses it too, and an attempt on a Series controller stopped part-way and needed a recovery).
pub struct Model { pub code: &'static str, pub pid: u16, pub name: &'static str, pub level: Level, pub downgrade: bool, pub fws: &'static [Fw] }

pub const MODELS: &[Model] = &[
    Model { code: "CRET", pid: 0x02ea, name: "Xbox One S controller (model 1708)", level: Level::Verified, downgrade: true, fws: &[
        Fw { file: "CRET_045E_02EA_v_5_23_6_0_h_AZDo_HtQUW8EyQpUwUP66UomNyKFDktVpGrJvaXjcR0=.bin", major: 5, minor: 23, build: 6 },
        Fw { file: "CRET_045E_02EA_v_3_1_1221_0_h_jTiIiA-dTfNAZIUbSuoMSX27Ig0xbGGxBRXtY1vHBbg=.bin", major: 3, minor: 1, build: 1221 },
    ] },
    Model { code: "MERL", pid: 0x0b12, name: "Xbox Series X|S controller (model 1914)", level: Level::Limited, downgrade: false, fws: &[
        Fw { file: "MERL_045E_0B12_v_5_23_6_0_h_jC-y7nRWRtQCHQCyi2rv6xtQpgikM6JG0r6lYE3A5pM=.bin", major: 5, minor: 23, build: 6 },
        Fw { file: "MERL_045E_0B12_v_5_13_3146_0_h_z1QZXheDmsxIIL4hbB2gd_X1H0lN-pbESC4FEGvv0gg=.bin", major: 5, minor: 13, build: 3146 },
    ] },
    Model { code: "DELP", pid: 0x0b00, name: "Xbox Elite Series 2 controller (model 1797)", level: Level::Unverified, downgrade: false, fws: &[
        Fw { file: "DELP_045E_0B00_v_5_23_6_0_h_JxWi1z5Qk2QjWtZUAC3puP7TebjR789X3GyCFqNKjtg=.bin", major: 5, minor: 23, build: 6 },
    ] },
    Model { code: "ZEPH", pid: 0x0b0a, name: "Xbox Adaptive Controller", level: Level::Unverified, downgrade: false, fws: &[
        Fw { file: "ZEPH_045E_0B0A_v_5_23_6_0_h_ZnK0Nu-AtZj861ppDU3Y-PQliz8HAAyzx9hGlTiiiP4=.bin", major: 5, minor: 23, build: 6 },
    ] },
    Model { code: "DURA", pid: 0x0b1a, name: "Xbox accessory (DURA)", level: Level::Unsupported, downgrade: false, fws: &[] },
    Model { code: "NORL", pid: 0x0b17, name: "Xbox accessory (NORL / ORRE)", level: Level::Unsupported, downgrade: false, fws: &[] },
    Model { code: "PARK", pid: 0x0b32, name: "Xbox accessory (PARK / NICO)", level: Level::Unsupported, downgrade: false, fws: &[] },
];

pub fn model_for_pid(pid: u16) -> Option<&'static Model> { MODELS.iter().find(|m| m.pid == pid) }

pub fn find_file(name: &str) -> Option<&'static Fw> { MODELS.iter().flat_map(|m| m.fws.iter()).find(|f| f.file == name) }

/// True when this change of version must be refused. `dirn` is the word used in the plan: "upgrade", "downgrade" or "same ...".
/// Also refused: a file older than the newest one known for the model, even when the USB version shows the same major.minor.
/// A controller left part-way through an update reports its older version, and "reinstalling" the older file there would repeat the
/// stage 2 write that made the Series controller restart.
/// Which parts XPadZap asks a controller about when it only wants to know what it is running (no file involved).
/// Part 2 is the main firmware on every family. The Series controller and the One S also have a part 3 that always carries the
/// same version when an update finished; if the two disagree, an earlier update was left unfinished. An update to 5.23.6 writes
/// part 2 last, so asking about part 2 alone would show such a controller as being on its old version with nothing wrong.
pub fn version_stages(m: &Model) -> &'static [u32] { if matches!(m.code, "MERL" | "CRET") { &[2, 3] } else { &[2] } }

/// The newest version known for a model in the built-in list.
pub fn newest_builtin(m: &Model) -> Option<(u16, u16, u32)> { m.fws.iter().map(|f| (f.major, f.minor, f.build)).max() }

/// `newest`: the newest version known for this model, built-in list and Microsoft's catalogue together (caller passes it).
pub fn downgrade_refused(m: &Model, dirn: &str, allow_downgrade: bool, ver: (u16, u16, u32), newest: Option<(u16, u16, u32)>) -> bool {
    if m.downgrade || allow_downgrade { return false; }
    dirn == "downgrade" || newest.map_or(false, |n| ver < n)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_questions_use_part_2_everywhere_and_part_3_on_the_series_pad_and_the_one_s() {
        for m in MODELS { assert!(version_stages(m).contains(&2), "{}", m.code); }
        assert_eq!(version_stages(model_for_pid(0x0b12).unwrap()), &[2, 3]);
        assert_eq!(version_stages(model_for_pid(0x02ea).unwrap()), &[2, 3]);
        assert_eq!(version_stages(model_for_pid(0x0b00).unwrap()), &[2]);
        assert_eq!(version_stages(model_for_pid(0x0b0a).unwrap()), &[2]);
    }

    /// The captured One S runs (5.23.6 to 3.1.1221 and back): on finished firmware parts 2 and 3 agree, part-way through the upgrade they do not.
    #[test]
    fn one_s_parts_2_and_3_agree_only_on_finished_firmware() {
        let fx: serde_json::Value = serde_json::from_str(include_str!("../tests/golden/sessions.json")).unwrap();
        for run in ["down", "up"] {
            let v = &fx[run]["sessions"][0]["versions"];
            assert!(v["2"].is_array() && v["2"] == v["3"], "{run}");
        }
        let v = &fx["up"]["sessions"][3]["versions"]; // part 3 is written, part 2 is not yet
        assert!(v["2"].is_array() && v["3"].is_array() && v["2"] != v["3"]);
    }

    #[test]
    fn only_the_one_s_may_go_back_to_older_firmware() {
        for m in MODELS { assert_eq!(m.downgrade, m.code == "CRET", "{}", m.code); }
        let merl = model_for_pid(0x0b12).unwrap();
        let cret = model_for_pid(0x02ea).unwrap();
        let (old, new) = ((5, 13, 3146), (5, 23, 6));
        let nb = newest_builtin(merl);
        assert!(downgrade_refused(merl, "downgrade", false, old, nb));
        assert!(!downgrade_refused(merl, "downgrade", true, old, nb));      // the hidden command-line override
        assert!(!downgrade_refused(merl, "upgrade", false, new, nb));
        assert!(!downgrade_refused(merl, "same version, rewrite", false, new, nb));
        assert!(downgrade_refused(merl, "same version, rewrite", false, old, nb)); // half-finished pad reporting 5.13, old file
        assert!(downgrade_refused(merl, "upgrade", false, old, nb));        // never write an older file, whatever the pad reports
        // a newer file in Microsoft's catalogue than the built-in list: the built-in newest is now behind
        assert!(downgrade_refused(merl, "same version, rewrite", false, (5, 23, 6), Some((5, 24, 0))));
        assert!(!downgrade_refused(merl, "upgrade", false, (5, 24, 0), Some((5, 24, 0))));
        assert!(!downgrade_refused(cret, "downgrade", false, (3, 1, 1221), newest_builtin(cret)));
    }
    #[test]
    fn the_series_pad_is_tested_once_not_fully() {
        assert!(matches!(model_for_pid(0x0b12).unwrap().level, Level::Limited));
        assert!(matches!(model_for_pid(0x02ea).unwrap().level, Level::Verified));
    }
}
