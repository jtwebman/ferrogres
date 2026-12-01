//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_portuguese.c`
//! by `crates/types/tools/snowball_gen.py`; do not edit.
#![allow(
    non_upper_case_globals,
    non_snake_case,
    unused_mut,
    unused_variables,
    unused_assignments,
    unused_labels,
    unused_parens,
    unreachable_code,
    dead_code,
    clippy::all
)]

use super::*;

#[derive(Default)]
pub struct Local {
    pub i_p2: i32,
    pub i_p1: i32,
    pub i_pV: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 2] = [97, 126];
static S_1: [u8; 2] = [111, 126];
static S_2: [u8; 2] = [195, 163];
static S_3: [u8; 2] = [195, 181];
static S_4: [u8; 3] = [108, 111, 103];
static S_5: [u8; 1] = [117];
static S_6: [u8; 4] = [101, 110, 116, 101];
static S_7: [u8; 2] = [97, 116];
static S_8: [u8; 2] = [97, 116];
static S_9: [u8; 2] = [105, 114];
static S_10: [u8; 1] = [99];
static S_0_1: [u8; 2] = [195, 163];
static S_0_2: [u8; 2] = [195, 181];
static S_1_1: [u8; 2] = [97, 126];
static S_1_2: [u8; 2] = [111, 126];
static S_2_0: [u8; 2] = [105, 99];
static S_2_1: [u8; 2] = [97, 100];
static S_2_2: [u8; 2] = [111, 115];
static S_2_3: [u8; 2] = [105, 118];
static S_3_0: [u8; 4] = [97, 110, 116, 101];
static S_3_1: [u8; 4] = [97, 118, 101, 108];
static S_3_2: [u8; 5] = [195, 173, 118, 101, 108];
static S_4_0: [u8; 2] = [105, 99];
static S_4_1: [u8; 4] = [97, 98, 105, 108];
static S_4_2: [u8; 2] = [105, 118];
static S_5_0: [u8; 3] = [105, 99, 97];
static S_5_1: [u8; 6] = [195, 162, 110, 99, 105, 97];
static S_5_2: [u8; 6] = [195, 170, 110, 99, 105, 97];
static S_5_3: [u8; 5] = [108, 111, 103, 105, 97];
static S_5_4: [u8; 3] = [105, 114, 97];
static S_5_5: [u8; 5] = [97, 100, 111, 114, 97];
static S_5_6: [u8; 3] = [111, 115, 97];
static S_5_7: [u8; 4] = [105, 115, 116, 97];
static S_5_8: [u8; 3] = [105, 118, 97];
static S_5_9: [u8; 3] = [101, 122, 97];
static S_5_10: [u8; 5] = [105, 100, 97, 100, 101];
static S_5_11: [u8; 4] = [97, 110, 116, 101];
static S_5_12: [u8; 5] = [109, 101, 110, 116, 101];
static S_5_13: [u8; 6] = [97, 109, 101, 110, 116, 101];
static S_5_14: [u8; 5] = [195, 161, 118, 101, 108];
static S_5_15: [u8; 5] = [195, 173, 118, 101, 108];
static S_5_16: [u8; 3] = [105, 99, 111];
static S_5_17: [u8; 4] = [105, 115, 109, 111];
static S_5_18: [u8; 3] = [111, 115, 111];
static S_5_19: [u8; 6] = [97, 109, 101, 110, 116, 111];
static S_5_20: [u8; 6] = [105, 109, 101, 110, 116, 111];
static S_5_21: [u8; 3] = [105, 118, 111];
static S_5_22: [u8; 6] = [97, 195, 167, 97, 126, 111];
static S_5_23: [u8; 6] = [117, 195, 167, 97, 126, 111];
static S_5_24: [u8; 4] = [97, 100, 111, 114];
static S_5_25: [u8; 4] = [105, 99, 97, 115];
static S_5_26: [u8; 7] = [195, 170, 110, 99, 105, 97, 115];
static S_5_27: [u8; 6] = [108, 111, 103, 105, 97, 115];
static S_5_28: [u8; 4] = [105, 114, 97, 115];
static S_5_29: [u8; 6] = [97, 100, 111, 114, 97, 115];
static S_5_30: [u8; 4] = [111, 115, 97, 115];
static S_5_31: [u8; 5] = [105, 115, 116, 97, 115];
static S_5_32: [u8; 4] = [105, 118, 97, 115];
static S_5_33: [u8; 4] = [101, 122, 97, 115];
static S_5_34: [u8; 6] = [105, 100, 97, 100, 101, 115];
static S_5_35: [u8; 6] = [97, 100, 111, 114, 101, 115];
static S_5_36: [u8; 5] = [97, 110, 116, 101, 115];
static S_5_37: [u8; 7] = [97, 195, 167, 111, 126, 101, 115];
static S_5_38: [u8; 7] = [117, 195, 167, 111, 126, 101, 115];
static S_5_39: [u8; 4] = [105, 99, 111, 115];
static S_5_40: [u8; 5] = [105, 115, 109, 111, 115];
static S_5_41: [u8; 4] = [111, 115, 111, 115];
static S_5_42: [u8; 7] = [97, 109, 101, 110, 116, 111, 115];
static S_5_43: [u8; 7] = [105, 109, 101, 110, 116, 111, 115];
static S_5_44: [u8; 4] = [105, 118, 111, 115];
static S_6_0: [u8; 3] = [97, 100, 97];
static S_6_1: [u8; 3] = [105, 100, 97];
static S_6_2: [u8; 2] = [105, 97];
static S_6_3: [u8; 4] = [97, 114, 105, 97];
static S_6_4: [u8; 4] = [101, 114, 105, 97];
static S_6_5: [u8; 4] = [105, 114, 105, 97];
static S_6_6: [u8; 3] = [97, 114, 97];
static S_6_7: [u8; 3] = [101, 114, 97];
static S_6_8: [u8; 3] = [105, 114, 97];
static S_6_9: [u8; 3] = [97, 118, 97];
static S_6_10: [u8; 4] = [97, 115, 115, 101];
static S_6_11: [u8; 4] = [101, 115, 115, 101];
static S_6_12: [u8; 4] = [105, 115, 115, 101];
static S_6_13: [u8; 4] = [97, 115, 116, 101];
static S_6_14: [u8; 4] = [101, 115, 116, 101];
static S_6_15: [u8; 4] = [105, 115, 116, 101];
static S_6_16: [u8; 2] = [101, 105];
static S_6_17: [u8; 4] = [97, 114, 101, 105];
static S_6_18: [u8; 4] = [101, 114, 101, 105];
static S_6_19: [u8; 4] = [105, 114, 101, 105];
static S_6_20: [u8; 2] = [97, 109];
static S_6_21: [u8; 3] = [105, 97, 109];
static S_6_22: [u8; 5] = [97, 114, 105, 97, 109];
static S_6_23: [u8; 5] = [101, 114, 105, 97, 109];
static S_6_24: [u8; 5] = [105, 114, 105, 97, 109];
static S_6_25: [u8; 4] = [97, 114, 97, 109];
static S_6_26: [u8; 4] = [101, 114, 97, 109];
static S_6_27: [u8; 4] = [105, 114, 97, 109];
static S_6_28: [u8; 4] = [97, 118, 97, 109];
static S_6_29: [u8; 2] = [101, 109];
static S_6_30: [u8; 4] = [97, 114, 101, 109];
static S_6_31: [u8; 4] = [101, 114, 101, 109];
static S_6_32: [u8; 4] = [105, 114, 101, 109];
static S_6_33: [u8; 5] = [97, 115, 115, 101, 109];
static S_6_34: [u8; 5] = [101, 115, 115, 101, 109];
static S_6_35: [u8; 5] = [105, 115, 115, 101, 109];
static S_6_36: [u8; 3] = [97, 100, 111];
static S_6_37: [u8; 3] = [105, 100, 111];
static S_6_38: [u8; 4] = [97, 110, 100, 111];
static S_6_39: [u8; 4] = [101, 110, 100, 111];
static S_6_40: [u8; 4] = [105, 110, 100, 111];
static S_6_41: [u8; 5] = [97, 114, 97, 126, 111];
static S_6_42: [u8; 5] = [101, 114, 97, 126, 111];
static S_6_43: [u8; 5] = [105, 114, 97, 126, 111];
static S_6_44: [u8; 2] = [97, 114];
static S_6_45: [u8; 2] = [101, 114];
static S_6_46: [u8; 2] = [105, 114];
static S_6_47: [u8; 2] = [97, 115];
static S_6_48: [u8; 4] = [97, 100, 97, 115];
static S_6_49: [u8; 4] = [105, 100, 97, 115];
static S_6_50: [u8; 3] = [105, 97, 115];
static S_6_51: [u8; 5] = [97, 114, 105, 97, 115];
static S_6_52: [u8; 5] = [101, 114, 105, 97, 115];
static S_6_53: [u8; 5] = [105, 114, 105, 97, 115];
static S_6_54: [u8; 4] = [97, 114, 97, 115];
static S_6_55: [u8; 4] = [101, 114, 97, 115];
static S_6_56: [u8; 4] = [105, 114, 97, 115];
static S_6_57: [u8; 4] = [97, 118, 97, 115];
static S_6_58: [u8; 2] = [101, 115];
static S_6_59: [u8; 5] = [97, 114, 100, 101, 115];
static S_6_60: [u8; 5] = [101, 114, 100, 101, 115];
static S_6_61: [u8; 5] = [105, 114, 100, 101, 115];
static S_6_62: [u8; 4] = [97, 114, 101, 115];
static S_6_63: [u8; 4] = [101, 114, 101, 115];
static S_6_64: [u8; 4] = [105, 114, 101, 115];
static S_6_65: [u8; 5] = [97, 115, 115, 101, 115];
static S_6_66: [u8; 5] = [101, 115, 115, 101, 115];
static S_6_67: [u8; 5] = [105, 115, 115, 101, 115];
static S_6_68: [u8; 5] = [97, 115, 116, 101, 115];
static S_6_69: [u8; 5] = [101, 115, 116, 101, 115];
static S_6_70: [u8; 5] = [105, 115, 116, 101, 115];
static S_6_71: [u8; 2] = [105, 115];
static S_6_72: [u8; 3] = [97, 105, 115];
static S_6_73: [u8; 3] = [101, 105, 115];
static S_6_74: [u8; 5] = [97, 114, 101, 105, 115];
static S_6_75: [u8; 5] = [101, 114, 101, 105, 115];
static S_6_76: [u8; 5] = [105, 114, 101, 105, 115];
static S_6_77: [u8; 6] = [195, 161, 114, 101, 105, 115];
static S_6_78: [u8; 6] = [195, 169, 114, 101, 105, 115];
static S_6_79: [u8; 6] = [195, 173, 114, 101, 105, 115];
static S_6_80: [u8; 7] = [195, 161, 115, 115, 101, 105, 115];
static S_6_81: [u8; 7] = [195, 169, 115, 115, 101, 105, 115];
static S_6_82: [u8; 7] = [195, 173, 115, 115, 101, 105, 115];
static S_6_83: [u8; 6] = [195, 161, 118, 101, 105, 115];
static S_6_84: [u8; 5] = [195, 173, 101, 105, 115];
static S_6_85: [u8; 7] = [97, 114, 195, 173, 101, 105, 115];
static S_6_86: [u8; 7] = [101, 114, 195, 173, 101, 105, 115];
static S_6_87: [u8; 7] = [105, 114, 195, 173, 101, 105, 115];
static S_6_88: [u8; 4] = [97, 100, 111, 115];
static S_6_89: [u8; 4] = [105, 100, 111, 115];
static S_6_90: [u8; 4] = [97, 109, 111, 115];
static S_6_91: [u8; 7] = [195, 161, 114, 97, 109, 111, 115];
static S_6_92: [u8; 7] = [195, 169, 114, 97, 109, 111, 115];
static S_6_93: [u8; 7] = [195, 173, 114, 97, 109, 111, 115];
static S_6_94: [u8; 7] = [195, 161, 118, 97, 109, 111, 115];
static S_6_95: [u8; 6] = [195, 173, 97, 109, 111, 115];
static S_6_96: [u8; 8] = [97, 114, 195, 173, 97, 109, 111, 115];
static S_6_97: [u8; 8] = [101, 114, 195, 173, 97, 109, 111, 115];
static S_6_98: [u8; 8] = [105, 114, 195, 173, 97, 109, 111, 115];
static S_6_99: [u8; 4] = [101, 109, 111, 115];
static S_6_100: [u8; 6] = [97, 114, 101, 109, 111, 115];
static S_6_101: [u8; 6] = [101, 114, 101, 109, 111, 115];
static S_6_102: [u8; 6] = [105, 114, 101, 109, 111, 115];
static S_6_103: [u8; 8] = [195, 161, 115, 115, 101, 109, 111, 115];
static S_6_104: [u8; 8] = [195, 170, 115, 115, 101, 109, 111, 115];
static S_6_105: [u8; 8] = [195, 173, 115, 115, 101, 109, 111, 115];
static S_6_106: [u8; 4] = [105, 109, 111, 115];
static S_6_107: [u8; 5] = [97, 114, 109, 111, 115];
static S_6_108: [u8; 5] = [101, 114, 109, 111, 115];
static S_6_109: [u8; 5] = [105, 114, 109, 111, 115];
static S_6_110: [u8; 5] = [195, 161, 109, 111, 115];
static S_6_111: [u8; 5] = [97, 114, 195, 161, 115];
static S_6_112: [u8; 5] = [101, 114, 195, 161, 115];
static S_6_113: [u8; 5] = [105, 114, 195, 161, 115];
static S_6_114: [u8; 2] = [101, 117];
static S_6_115: [u8; 2] = [105, 117];
static S_6_116: [u8; 2] = [111, 117];
static S_6_117: [u8; 4] = [97, 114, 195, 161];
static S_6_118: [u8; 4] = [101, 114, 195, 161];
static S_6_119: [u8; 4] = [105, 114, 195, 161];
static S_7_0: [u8; 1] = [97];
static S_7_1: [u8; 1] = [105];
static S_7_2: [u8; 1] = [111];
static S_7_3: [u8; 2] = [111, 115];
static S_7_4: [u8; 2] = [195, 161];
static S_7_5: [u8; 2] = [195, 173];
static S_7_6: [u8; 2] = [195, 179];
static S_8_0: [u8; 1] = [101];
static S_8_1: [u8; 2] = [195, 167];
static S_8_2: [u8; 2] = [195, 169];
static S_8_3: [u8; 2] = [195, 170];
static G_V: [u8; 20] = [
    17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 19, 12, 2,
];
static A_0: [Among; 3] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: -2,
        result: 2,
        function: 0,
    },
];
static A_1: [Among; 3] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: -2,
        result: 2,
        function: 0,
    },
];
static A_2: [Among; 4] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_3: [Among; 3] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_4: [Among; 3] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_5: [Among; 45] = [
    Among {
        s: &S_5_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_2,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_5_3,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_4,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_5_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_8,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_5_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_10,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_5_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_12,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_5_13,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_5_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_19,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_20,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_21,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_5_22,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_23,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_5_24,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_26,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_5_27,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_28,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_5_29,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_30,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_31,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_32,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_5_33,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_34,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_5_35,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_36,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_37,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_38,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_5_39,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_40,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_41,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_42,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_43,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_44,
        substring_i: 0,
        result: 8,
        function: 0,
    },
];
static A_6: [Among; 120] = [
    Among {
        s: &S_6_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_3,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_4,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_5,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_17,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_18,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_19,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_20,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_21,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_22,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_23,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_24,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_25,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_26,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_27,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_28,
        substring_i: -8,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_29,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_30,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_31,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_32,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_33,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_34,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_35,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_36,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_37,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_38,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_39,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_40,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_41,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_42,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_43,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_44,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_45,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_46,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_47,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_48,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_49,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_50,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_51,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_52,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_53,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_54,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_55,
        substring_i: -8,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_56,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_57,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_58,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_59,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_60,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_61,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_62,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_63,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_64,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_65,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_66,
        substring_i: -8,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_67,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_68,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_69,
        substring_i: -11,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_70,
        substring_i: -12,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_71,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_72,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_73,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_74,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_75,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_76,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_77,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_78,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_79,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_80,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_81,
        substring_i: -8,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_82,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_83,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_84,
        substring_i: -11,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_85,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_86,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_87,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_88,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_89,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_90,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_91,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_92,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_93,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_94,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_95,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_96,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_97,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_98,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_99,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_100,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_101,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_102,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_103,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_104,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_105,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_106,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_107,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_108,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_109,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_110,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_111,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_112,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_113,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_114,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_115,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_116,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_117,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_118,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_119,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_7: [Among; 7] = [
    Among {
        s: &S_7_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_8: [Among; 4] = [
    Among {
        s: &S_8_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_8_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_8_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_8_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];

fn r_prelude(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    'l1: loop {
        v_1 = z.c;
        z.bra = z.c;
        if (((z.c + 1) >= z.l)
            || (((z.p[(z.c + 1) as usize] as i32) != 163)
                && ((z.p[(z.c + 1) as usize] as i32) != 181)))
        {
            among_var = 3;
        } else {
            among_var = find_among(z, &A_0, None);
        }
        z.ket = z.c;
        'lab0: {
            'l2: {
                match among_var {
                    1 => {
                        {
                            ret = slice_from_s(z, 2, &S_0);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 2, &S_1);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    3 => {
                        {
                            ret = skip_utf8(&z.p, z.c, z.l, 1);
                            if (ret < 0) {
                                break 'lab0;
                            }
                            z.c = ret;
                        }
                        break 'l2;
                    }
                    _ => {}
                }
            }
            continue 'l1;
        }
        z.c = v_1;
        break 'l1;
    }
    return 1;
}

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    z.x.i_pV = z.l;
    z.x.i_p1 = z.l;
    z.x.i_p2 = z.l;
    {
        v_1 = z.c;
        'lab0: {
            'l1: loop {
                v_2 = z.c;
                'lab1: {
                    if (in_grouping_u(z, &G_V, 97, 250, 0) != 0) {
                        break 'lab1;
                    }
                    'l2: loop {
                        v_3 = z.c;
                        'lab2: {
                            if (out_grouping_u(z, &G_V, 97, 250, 0) != 0) {
                                break 'lab2;
                            }
                            {
                                ret = out_grouping_u(z, &G_V, 97, 250, 1);
                                if (ret < 0) {
                                    break 'lab2;
                                }
                                z.c += ret;
                            }
                            break 'l2;
                        }
                        z.c = v_3;
                        if (in_grouping_u(z, &G_V, 97, 250, 0) != 0) {
                            break 'lab1;
                        }
                        {
                            ret = in_grouping_u(z, &G_V, 97, 250, 1);
                            if (ret < 0) {
                                break 'lab1;
                            }
                            z.c += ret;
                        }
                        break 'l2;
                    }
                    break 'l1;
                }
                z.c = v_2;
                if (out_grouping_u(z, &G_V, 97, 250, 0) != 0) {
                    break 'lab0;
                }
                'l3: loop {
                    v_4 = z.c;
                    'lab3: {
                        if (out_grouping_u(z, &G_V, 97, 250, 0) != 0) {
                            break 'lab3;
                        }
                        {
                            ret = out_grouping_u(z, &G_V, 97, 250, 1);
                            if (ret < 0) {
                                break 'lab3;
                            }
                            z.c += ret;
                        }
                        break 'l3;
                    }
                    z.c = v_4;
                    if (in_grouping_u(z, &G_V, 97, 250, 0) != 0) {
                        break 'lab0;
                    }
                    {
                        ret = skip_utf8(&z.p, z.c, z.l, 1);
                        if (ret < 0) {
                            break 'lab0;
                        }
                        z.c = ret;
                    }
                    break 'l3;
                }
                break 'l1;
            }
            z.x.i_pV = z.c;
        }
        z.c = v_1;
    }
    {
        v_5 = z.c;
        'lab4: {
            {
                ret = out_grouping_u(z, &G_V, 97, 250, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 250, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            z.x.i_p1 = z.c;
            {
                ret = out_grouping_u(z, &G_V, 97, 250, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 250, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            z.x.i_p2 = z.c;
        }
        z.c = v_5;
    }
    return 1;
}

fn r_postlude(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    'l1: loop {
        v_1 = z.c;
        z.bra = z.c;
        if (((z.c + 1) >= z.l) || ((z.p[(z.c + 1) as usize] as i32) != 126)) {
            among_var = 3;
        } else {
            among_var = find_among(z, &A_1, None);
        }
        z.ket = z.c;
        'lab0: {
            'l2: {
                match among_var {
                    1 => {
                        {
                            ret = slice_from_s(z, 2, &S_2);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 2, &S_3);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    3 => {
                        {
                            ret = skip_utf8(&z.p, z.c, z.l, 1);
                            if (ret < 0) {
                                break 'lab0;
                            }
                            z.c = ret;
                        }
                        break 'l2;
                    }
                    _ => {}
                }
            }
            continue 'l1;
        }
        z.c = v_1;
        break 'l1;
    }
    return 1;
}

fn r_RV(z: &mut Z) -> i32 {
    return ((z.x.i_pV <= z.c) as i32);
}

fn r_R1(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= z.c) as i32);
}

fn r_R2(z: &mut Z) -> i32 {
    return ((z.x.i_p2 <= z.c) as i32);
}

fn r_standard_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((823330 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_5, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = r_R2(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = r_R2(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 3, &S_4);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = r_R2(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 1, &S_5);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = r_R2(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 4, &S_6);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    v_1 = (z.l - z.c);
                    z.ket = z.c;
                    'lab0: {
                        if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                            || !(((4718616 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                        {
                            z.c = (z.l - v_1);
                            break 'lab0;
                        }
                        among_var = find_among_b(z, &A_2, None);
                        if !(among_var != 0) {
                            z.c = (z.l - v_1);
                            break 'lab0;
                        }
                        z.bra = z.c;
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                z.c = (z.l - v_1);
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        'l2: {
                            match among_var {
                                1 => {
                                    z.ket = z.c;
                                    if !(eq_s_b(z, 2, &S_7) != 0) {
                                        z.c = (z.l - v_1);
                                        break 'lab0;
                                    }
                                    z.bra = z.c;
                                    {
                                        ret = r_R2(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_1);
                                            break 'lab0;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    {
                                        ret = slice_del(z);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l2;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = r_R2(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    v_2 = (z.l - z.c);
                    z.ket = z.c;
                    'lab1: {
                        if (((z.c - 3) <= z.lb)
                            || (((z.p[(z.c - 1) as usize] as i32) != 101)
                                && ((z.p[(z.c - 1) as usize] as i32) != 108)))
                        {
                            z.c = (z.l - v_2);
                            break 'lab1;
                        }
                        if !(find_among_b(z, &A_3, None) != 0) {
                            z.c = (z.l - v_2);
                            break 'lab1;
                        }
                        z.bra = z.c;
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                z.c = (z.l - v_2);
                                break 'lab1;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                    }
                }
                break 'l1;
            }
            7 => {
                {
                    ret = r_R2(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    v_3 = (z.l - z.c);
                    z.ket = z.c;
                    'lab2: {
                        if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                            || !(((4198408 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                        {
                            z.c = (z.l - v_3);
                            break 'lab2;
                        }
                        if !(find_among_b(z, &A_4, None) != 0) {
                            z.c = (z.l - v_3);
                            break 'lab2;
                        }
                        z.bra = z.c;
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                z.c = (z.l - v_3);
                                break 'lab2;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                    }
                }
                break 'l1;
            }
            8 => {
                {
                    ret = r_R2(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    v_4 = (z.l - z.c);
                    z.ket = z.c;
                    'lab3: {
                        if !(eq_s_b(z, 2, &S_8) != 0) {
                            z.c = (z.l - v_4);
                            break 'lab3;
                        }
                        z.bra = z.c;
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                z.c = (z.l - v_4);
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                    }
                }
                break 'l1;
            }
            9 => {
                {
                    ret = r_RV(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
                    return 0;
                }
                z.c -= 1;
                {
                    ret = slice_from_s(z, 2, &S_9);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            _ => {}
        }
    }
    return 1;
}

fn r_verb_suffix(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        if (z.c < z.x.i_pV) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_pV;
        z.ket = z.c;
        if !(find_among_b(z, &A_6, None) != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        {
            ret = slice_del(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.lb = v_1;
    }
    return 1;
}

fn r_residual_suffix(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_7, None) != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = r_RV(z);
        if (ret <= 0) {
            return ret;
        }
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_residual_form(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_8, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = r_RV(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.ket = z.c;
                'l2: loop {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 117)) {
                            break 'lab0;
                        }
                        z.c -= 1;
                        z.bra = z.c;
                        {
                            v_2 = (z.l - z.c);
                            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 103)) {
                                break 'lab0;
                            }
                            z.c -= 1;
                            z.c = (z.l - v_2);
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
                        return 0;
                    }
                    z.c -= 1;
                    z.bra = z.c;
                    {
                        v_3 = (z.l - z.c);
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 99)) {
                            return 0;
                        }
                        z.c -= 1;
                        z.c = (z.l - v_3);
                    }
                    break 'l2;
                }
                {
                    ret = r_RV(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 1, &S_10);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            _ => {}
        }
    }
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    {
        v_1 = z.c;
        {
            ret = r_prelude(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    {
        ret = r_mark_regions(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_2 = (z.l - z.c);
        'lab0: {
            'l1: loop {
                v_3 = (z.l - z.c);
                'lab1: {
                    {
                        v_4 = (z.l - z.c);
                        'l2: loop {
                            v_5 = (z.l - z.c);
                            'lab2: {
                                {
                                    ret = r_standard_suffix(z);
                                    if (ret == 0) {
                                        break 'lab2;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                break 'l2;
                            }
                            z.c = (z.l - v_5);
                            {
                                ret = r_verb_suffix(z);
                                if (ret == 0) {
                                    break 'lab1;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        z.c = (z.l - v_4);
                        {
                            v_6 = (z.l - z.c);
                            z.ket = z.c;
                            'lab3: {
                                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
                                    break 'lab3;
                                }
                                z.c -= 1;
                                z.bra = z.c;
                                {
                                    v_7 = (z.l - z.c);
                                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 99)) {
                                        break 'lab3;
                                    }
                                    z.c -= 1;
                                    z.c = (z.l - v_7);
                                }
                                {
                                    ret = r_RV(z);
                                    if (ret == 0) {
                                        break 'lab3;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                {
                                    ret = slice_del(z);
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                            }
                            z.c = (z.l - v_6);
                        }
                    }
                    break 'l1;
                }
                z.c = (z.l - v_3);
                {
                    ret = r_residual_suffix(z);
                    if (ret == 0) {
                        break 'lab0;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_8 = (z.l - z.c);
        {
            ret = r_residual_form(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_8);
    }
    z.c = z.lb;
    {
        v_9 = z.c;
        {
            ret = r_postlude(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_9;
    }
    return 1;
}
