// Generated from the output of contrib/fuzzystrmatch/daitch_mokotoff_header.pl
// (daitch_mokotoff.h): the coding chart. Logic is in daitch_mokotoff.rs.

use crate::daitch_mokotoff::{Codes, Letter};

pub static CODES_0_1_X: &[Codes] = &[["0", "1", "X"]];
pub static CODES_0_7_X: &[Codes] = &[["0", "7", "X"]];
pub static CODES_0_X_X: &[Codes] = &[["0", "X", "X"]];
pub static CODES_1_1_X: &[Codes] = &[["1", "1", "X"]];
pub static CODES_1_X_X: &[Codes] = &[["1", "X", "X"]];
pub static CODES_1_X_X_OR_4_4_4: &[Codes] = &[["1", "X", "X"], ["4", "4", "4"]];
pub static CODES_2_43_43: &[Codes] = &[["2", "43", "43"]];
pub static CODES_2_4_4: &[Codes] = &[["2", "4", "4"]];
pub static CODES_3_3_3: &[Codes] = &[["3", "3", "3"]];
pub static CODES_3_3_3_OR_4_4_4: &[Codes] = &[["3", "3", "3"], ["4", "4", "4"]];
pub static CODES_4_4_4: &[Codes] = &[["4", "4", "4"]];
pub static CODES_5_54_54: &[Codes] = &[["5", "54", "54"]];
pub static CODES_5_5_5: &[Codes] = &[["5", "5", "5"]];
pub static CODES_5_5_5_OR_45_45_45: &[Codes] = &[["5", "5", "5"], ["45", "45", "45"]];
pub static CODES_5_5_5_OR_4_4_4: &[Codes] = &[["5", "5", "5"], ["4", "4", "4"]];
pub static CODES_5_5_X: &[Codes] = &[["5", "5", "X"]];
pub static CODES_66_66_66: &[Codes] = &[["66", "66", "66"]];
pub static CODES_6_6_6: &[Codes] = &[["6", "6", "6"]];
pub static CODES_7_7_7: &[Codes] = &[["7", "7", "7"]];
pub static CODES_8_8_8: &[Codes] = &[["8", "8", "8"]];
pub static CODES_94_94_94_OR_4_4_4: &[Codes] = &[["94", "94", "94"], ["4", "4", "4"]];
pub static CODES_9_9_9: &[Codes] = &[["9", "9", "9"]];
pub static CODES_X_X_6_OR_X_X_X: &[Codes] = &[["X", "X", "6"], ["X", "X", "X"]];
pub static LETTER_A: &[Letter] = &[
    Letter {
        letter: b'I',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
    Letter {
        letter: b'J',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
    Letter {
        letter: b'U',
        letters: None,
        codes: Some(CODES_0_7_X),
    },
    Letter {
        letter: b'Y',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
];
pub static LETTER_CH: &[Letter] = &[Letter {
    letter: b'S',
    letters: None,
    codes: Some(CODES_5_54_54),
}];
pub static LETTER_CS: &[Letter] = &[Letter {
    letter: b'Z',
    letters: None,
    codes: Some(CODES_4_4_4),
}];
pub static LETTER_CZ: &[Letter] = &[Letter {
    letter: b'S',
    letters: None,
    codes: Some(CODES_4_4_4),
}];
pub static LETTER_C: &[Letter] = &[
    Letter {
        letter: b'H',
        letters: Some(LETTER_CH),
        codes: Some(CODES_5_5_5_OR_4_4_4),
    },
    Letter {
        letter: b'K',
        letters: None,
        codes: Some(CODES_5_5_5_OR_45_45_45),
    },
    Letter {
        letter: b'S',
        letters: Some(LETTER_CS),
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'Z',
        letters: Some(LETTER_CZ),
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_DR: &[Letter] = &[
    Letter {
        letter: b'S',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'Z',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_DS: &[Letter] = &[
    Letter {
        letter: b'H',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'Z',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_DZ: &[Letter] = &[
    Letter {
        letter: b'H',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'S',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_D: &[Letter] = &[
    Letter {
        letter: b'R',
        letters: Some(LETTER_DR),
        codes: None,
    },
    Letter {
        letter: b'S',
        letters: Some(LETTER_DS),
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'T',
        letters: None,
        codes: Some(CODES_3_3_3),
    },
    Letter {
        letter: b'Z',
        letters: Some(LETTER_DZ),
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_E: &[Letter] = &[
    Letter {
        letter: b'I',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
    Letter {
        letter: b'J',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
    Letter {
        letter: b'U',
        letters: None,
        codes: Some(CODES_1_1_X),
    },
    Letter {
        letter: b'Y',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
];
pub static LETTER_F: &[Letter] = &[Letter {
    letter: b'B',
    letters: None,
    codes: Some(CODES_7_7_7),
}];
pub static LETTER_I: &[Letter] = &[
    Letter {
        letter: b'A',
        letters: None,
        codes: Some(CODES_1_X_X),
    },
    Letter {
        letter: b'E',
        letters: None,
        codes: Some(CODES_1_X_X),
    },
    Letter {
        letter: b'O',
        letters: None,
        codes: Some(CODES_1_X_X),
    },
    Letter {
        letter: b'U',
        letters: None,
        codes: Some(CODES_1_X_X),
    },
];
pub static LETTER_K: &[Letter] = &[
    Letter {
        letter: b'H',
        letters: None,
        codes: Some(CODES_5_5_5),
    },
    Letter {
        letter: b'S',
        letters: None,
        codes: Some(CODES_5_54_54),
    },
];
pub static LETTER_M: &[Letter] = &[Letter {
    letter: b'N',
    letters: None,
    codes: Some(CODES_66_66_66),
}];
pub static LETTER_N: &[Letter] = &[Letter {
    letter: b'M',
    letters: None,
    codes: Some(CODES_66_66_66),
}];
pub static LETTER_O: &[Letter] = &[
    Letter {
        letter: b'I',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
    Letter {
        letter: b'J',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
    Letter {
        letter: b'Y',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
];
pub static LETTER_P: &[Letter] = &[
    Letter {
        letter: b'F',
        letters: None,
        codes: Some(CODES_7_7_7),
    },
    Letter {
        letter: b'H',
        letters: None,
        codes: Some(CODES_7_7_7),
    },
];
pub static LETTER_R: &[Letter] = &[
    Letter {
        letter: b'S',
        letters: None,
        codes: Some(CODES_94_94_94_OR_4_4_4),
    },
    Letter {
        letter: b'Z',
        letters: None,
        codes: Some(CODES_94_94_94_OR_4_4_4),
    },
];
pub static LETTER_SCHTC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_2_4_4),
}];
pub static LETTER_SCHTSC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_2_4_4),
}];
pub static LETTER_SCHTS: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_SCHTSC),
        codes: None,
    },
    Letter {
        letter: b'H',
        letters: None,
        codes: Some(CODES_2_4_4),
    },
];
pub static LETTER_SCHT: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_SCHTC),
        codes: None,
    },
    Letter {
        letter: b'S',
        letters: Some(LETTER_SCHTS),
        codes: None,
    },
];
pub static LETTER_SCH: &[Letter] = &[
    Letter {
        letter: b'D',
        letters: None,
        codes: Some(CODES_2_43_43),
    },
    Letter {
        letter: b'T',
        letters: Some(LETTER_SCHT),
        codes: Some(CODES_2_43_43),
    },
];
pub static LETTER_SC: &[Letter] = &[Letter {
    letter: b'H',
    letters: Some(LETTER_SCH),
    codes: Some(CODES_4_4_4),
}];
pub static LETTER_SHC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_2_4_4),
}];
pub static LETTER_SHTC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_2_4_4),
}];
pub static LETTER_SHTS: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_2_4_4),
}];
pub static LETTER_SHT: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_SHTC),
        codes: None,
    },
    Letter {
        letter: b'S',
        letters: Some(LETTER_SHTS),
        codes: None,
    },
];
pub static LETTER_SH: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_SHC),
        codes: None,
    },
    Letter {
        letter: b'D',
        letters: None,
        codes: Some(CODES_2_43_43),
    },
    Letter {
        letter: b'T',
        letters: Some(LETTER_SHT),
        codes: Some(CODES_2_43_43),
    },
];
pub static LETTER_STC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_2_4_4),
}];
pub static LETTER_STR: &[Letter] = &[
    Letter {
        letter: b'S',
        letters: None,
        codes: Some(CODES_2_4_4),
    },
    Letter {
        letter: b'Z',
        letters: None,
        codes: Some(CODES_2_4_4),
    },
];
pub static LETTER_STSC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_2_4_4),
}];
pub static LETTER_STS: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_STSC),
        codes: None,
    },
    Letter {
        letter: b'H',
        letters: None,
        codes: Some(CODES_2_4_4),
    },
];
pub static LETTER_ST: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_STC),
        codes: None,
    },
    Letter {
        letter: b'R',
        letters: Some(LETTER_STR),
        codes: None,
    },
    Letter {
        letter: b'S',
        letters: Some(LETTER_STS),
        codes: None,
    },
];
pub static LETTER_SZC: &[Letter] = &[
    Letter {
        letter: b'S',
        letters: None,
        codes: Some(CODES_2_4_4),
    },
    Letter {
        letter: b'Z',
        letters: None,
        codes: Some(CODES_2_4_4),
    },
];
pub static LETTER_SZ: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_SZC),
        codes: None,
    },
    Letter {
        letter: b'D',
        letters: None,
        codes: Some(CODES_2_43_43),
    },
    Letter {
        letter: b'T',
        letters: None,
        codes: Some(CODES_2_43_43),
    },
];
pub static LETTER_S: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_SC),
        codes: Some(CODES_2_4_4),
    },
    Letter {
        letter: b'D',
        letters: None,
        codes: Some(CODES_2_43_43),
    },
    Letter {
        letter: b'H',
        letters: Some(LETTER_SH),
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'T',
        letters: Some(LETTER_ST),
        codes: Some(CODES_2_43_43),
    },
    Letter {
        letter: b'Z',
        letters: Some(LETTER_SZ),
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_TC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_4_4_4),
}];
pub static LETTER_TR: &[Letter] = &[
    Letter {
        letter: b'S',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'Z',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_TSC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_4_4_4),
}];
pub static LETTER_TS: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_TSC),
        codes: None,
    },
    Letter {
        letter: b'H',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'Z',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_TTC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_4_4_4),
}];
pub static LETTER_TTSC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_4_4_4),
}];
pub static LETTER_TTS: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_TTSC),
        codes: None,
    },
    Letter {
        letter: b'Z',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_TT: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_TTC),
        codes: None,
    },
    Letter {
        letter: b'S',
        letters: Some(LETTER_TTS),
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'Z',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_TZ: &[Letter] = &[Letter {
    letter: b'S',
    letters: None,
    codes: Some(CODES_4_4_4),
}];
pub static LETTER_T: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_TC),
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'H',
        letters: None,
        codes: Some(CODES_3_3_3),
    },
    Letter {
        letter: b'R',
        letters: Some(LETTER_TR),
        codes: None,
    },
    Letter {
        letter: b'S',
        letters: Some(LETTER_TS),
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'T',
        letters: Some(LETTER_TT),
        codes: None,
    },
    Letter {
        letter: b'Z',
        letters: Some(LETTER_TZ),
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_U: &[Letter] = &[
    Letter {
        letter: b'E',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
    Letter {
        letter: b'I',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
    Letter {
        letter: b'J',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
    Letter {
        letter: b'Y',
        letters: None,
        codes: Some(CODES_0_1_X),
    },
];
pub static LETTER_ZDZ: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_2_4_4),
}];
pub static LETTER_ZD: &[Letter] = &[Letter {
    letter: b'Z',
    letters: Some(LETTER_ZDZ),
    codes: Some(CODES_2_4_4),
}];
pub static LETTER_ZHDZ: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_2_4_4),
}];
pub static LETTER_ZHD: &[Letter] = &[Letter {
    letter: b'Z',
    letters: Some(LETTER_ZHDZ),
    codes: None,
}];
pub static LETTER_ZH: &[Letter] = &[Letter {
    letter: b'D',
    letters: Some(LETTER_ZHD),
    codes: Some(CODES_2_43_43),
}];
pub static LETTER_ZSC: &[Letter] = &[Letter {
    letter: b'H',
    letters: None,
    codes: Some(CODES_4_4_4),
}];
pub static LETTER_ZS: &[Letter] = &[
    Letter {
        letter: b'C',
        letters: Some(LETTER_ZSC),
        codes: None,
    },
    Letter {
        letter: b'H',
        letters: None,
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_Z: &[Letter] = &[
    Letter {
        letter: b'D',
        letters: Some(LETTER_ZD),
        codes: Some(CODES_2_43_43),
    },
    Letter {
        letter: b'H',
        letters: Some(LETTER_ZH),
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'S',
        letters: Some(LETTER_ZS),
        codes: Some(CODES_4_4_4),
    },
];
pub static LETTER_: &[Letter] = &[
    Letter {
        letter: b'A',
        letters: Some(LETTER_A),
        codes: Some(CODES_0_X_X),
    },
    Letter {
        letter: b'B',
        letters: None,
        codes: Some(CODES_7_7_7),
    },
    Letter {
        letter: b'C',
        letters: Some(LETTER_C),
        codes: Some(CODES_5_5_5_OR_4_4_4),
    },
    Letter {
        letter: b'D',
        letters: Some(LETTER_D),
        codes: Some(CODES_3_3_3),
    },
    Letter {
        letter: b'E',
        letters: Some(LETTER_E),
        codes: Some(CODES_0_X_X),
    },
    Letter {
        letter: b'F',
        letters: Some(LETTER_F),
        codes: Some(CODES_7_7_7),
    },
    Letter {
        letter: b'G',
        letters: None,
        codes: Some(CODES_5_5_5),
    },
    Letter {
        letter: b'H',
        letters: None,
        codes: Some(CODES_5_5_X),
    },
    Letter {
        letter: b'I',
        letters: Some(LETTER_I),
        codes: Some(CODES_0_X_X),
    },
    Letter {
        letter: b'J',
        letters: None,
        codes: Some(CODES_1_X_X_OR_4_4_4),
    },
    Letter {
        letter: b'K',
        letters: Some(LETTER_K),
        codes: Some(CODES_5_5_5),
    },
    Letter {
        letter: b'L',
        letters: None,
        codes: Some(CODES_8_8_8),
    },
    Letter {
        letter: b'M',
        letters: Some(LETTER_M),
        codes: Some(CODES_6_6_6),
    },
    Letter {
        letter: b'N',
        letters: Some(LETTER_N),
        codes: Some(CODES_6_6_6),
    },
    Letter {
        letter: b'O',
        letters: Some(LETTER_O),
        codes: Some(CODES_0_X_X),
    },
    Letter {
        letter: b'P',
        letters: Some(LETTER_P),
        codes: Some(CODES_7_7_7),
    },
    Letter {
        letter: b'Q',
        letters: None,
        codes: Some(CODES_5_5_5),
    },
    Letter {
        letter: b'R',
        letters: Some(LETTER_R),
        codes: Some(CODES_9_9_9),
    },
    Letter {
        letter: b'S',
        letters: Some(LETTER_S),
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'T',
        letters: Some(LETTER_T),
        codes: Some(CODES_3_3_3),
    },
    Letter {
        letter: b'U',
        letters: Some(LETTER_U),
        codes: Some(CODES_0_X_X),
    },
    Letter {
        letter: b'V',
        letters: None,
        codes: Some(CODES_7_7_7),
    },
    Letter {
        letter: b'W',
        letters: None,
        codes: Some(CODES_7_7_7),
    },
    Letter {
        letter: b'X',
        letters: None,
        codes: Some(CODES_5_54_54),
    },
    Letter {
        letter: b'Y',
        letters: None,
        codes: Some(CODES_1_X_X),
    },
    Letter {
        letter: b'Z',
        letters: Some(LETTER_Z),
        codes: Some(CODES_4_4_4),
    },
    Letter {
        letter: b'a',
        letters: None,
        codes: Some(CODES_X_X_6_OR_X_X_X),
    },
    Letter {
        letter: b'e',
        letters: None,
        codes: Some(CODES_X_X_6_OR_X_X_X),
    },
    Letter {
        letter: b't',
        letters: None,
        codes: Some(CODES_3_3_3_OR_4_4_4),
    },
];
