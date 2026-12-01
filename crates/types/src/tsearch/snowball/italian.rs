//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_italian.c`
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

static S_0: [u8; 2] = [195, 160];
static S_1: [u8; 2] = [195, 168];
static S_2: [u8; 2] = [195, 172];
static S_3: [u8; 2] = [195, 178];
static S_4: [u8; 2] = [195, 185];
static S_5: [u8; 2] = [113, 85];
static S_6: [u8; 1] = [85];
static S_7: [u8; 1] = [73];
static S_8: [u8; 5] = [100, 105, 118, 97, 110];
static S_9: [u8; 1] = [105];
static S_10: [u8; 1] = [117];
static S_11: [u8; 1] = [101];
static S_12: [u8; 2] = [105, 99];
static S_13: [u8; 3] = [108, 111, 103];
static S_14: [u8; 1] = [117];
static S_15: [u8; 4] = [101, 110, 116, 101];
static S_16: [u8; 2] = [97, 116];
static S_17: [u8; 2] = [97, 116];
static S_18: [u8; 2] = [105, 99];
static S_0_1: [u8; 2] = [113, 117];
static S_0_2: [u8; 2] = [195, 161];
static S_0_3: [u8; 2] = [195, 169];
static S_0_4: [u8; 2] = [195, 173];
static S_0_5: [u8; 2] = [195, 179];
static S_0_6: [u8; 2] = [195, 186];
static S_1_1: [u8; 1] = [73];
static S_1_2: [u8; 1] = [85];
static S_2_0: [u8; 2] = [108, 97];
static S_2_1: [u8; 4] = [99, 101, 108, 97];
static S_2_2: [u8; 6] = [103, 108, 105, 101, 108, 97];
static S_2_3: [u8; 4] = [109, 101, 108, 97];
static S_2_4: [u8; 4] = [116, 101, 108, 97];
static S_2_5: [u8; 4] = [118, 101, 108, 97];
static S_2_6: [u8; 2] = [108, 101];
static S_2_7: [u8; 4] = [99, 101, 108, 101];
static S_2_8: [u8; 6] = [103, 108, 105, 101, 108, 101];
static S_2_9: [u8; 4] = [109, 101, 108, 101];
static S_2_10: [u8; 4] = [116, 101, 108, 101];
static S_2_11: [u8; 4] = [118, 101, 108, 101];
static S_2_12: [u8; 2] = [110, 101];
static S_2_13: [u8; 4] = [99, 101, 110, 101];
static S_2_14: [u8; 6] = [103, 108, 105, 101, 110, 101];
static S_2_15: [u8; 4] = [109, 101, 110, 101];
static S_2_16: [u8; 4] = [115, 101, 110, 101];
static S_2_17: [u8; 4] = [116, 101, 110, 101];
static S_2_18: [u8; 4] = [118, 101, 110, 101];
static S_2_19: [u8; 2] = [99, 105];
static S_2_20: [u8; 2] = [108, 105];
static S_2_21: [u8; 4] = [99, 101, 108, 105];
static S_2_22: [u8; 6] = [103, 108, 105, 101, 108, 105];
static S_2_23: [u8; 4] = [109, 101, 108, 105];
static S_2_24: [u8; 4] = [116, 101, 108, 105];
static S_2_25: [u8; 4] = [118, 101, 108, 105];
static S_2_26: [u8; 3] = [103, 108, 105];
static S_2_27: [u8; 2] = [109, 105];
static S_2_28: [u8; 2] = [115, 105];
static S_2_29: [u8; 2] = [116, 105];
static S_2_30: [u8; 2] = [118, 105];
static S_2_31: [u8; 2] = [108, 111];
static S_2_32: [u8; 4] = [99, 101, 108, 111];
static S_2_33: [u8; 6] = [103, 108, 105, 101, 108, 111];
static S_2_34: [u8; 4] = [109, 101, 108, 111];
static S_2_35: [u8; 4] = [116, 101, 108, 111];
static S_2_36: [u8; 4] = [118, 101, 108, 111];
static S_3_0: [u8; 4] = [97, 110, 100, 111];
static S_3_1: [u8; 4] = [101, 110, 100, 111];
static S_3_2: [u8; 2] = [97, 114];
static S_3_3: [u8; 2] = [101, 114];
static S_3_4: [u8; 2] = [105, 114];
static S_4_0: [u8; 2] = [105, 99];
static S_4_1: [u8; 4] = [97, 98, 105, 108];
static S_4_2: [u8; 2] = [111, 115];
static S_4_3: [u8; 2] = [105, 118];
static S_5_0: [u8; 2] = [105, 99];
static S_5_1: [u8; 4] = [97, 98, 105, 108];
static S_5_2: [u8; 2] = [105, 118];
static S_6_0: [u8; 3] = [105, 99, 97];
static S_6_1: [u8; 5] = [108, 111, 103, 105, 97];
static S_6_2: [u8; 3] = [111, 115, 97];
static S_6_3: [u8; 4] = [105, 115, 116, 97];
static S_6_4: [u8; 3] = [105, 118, 97];
static S_6_5: [u8; 4] = [97, 110, 122, 97];
static S_6_6: [u8; 4] = [101, 110, 122, 97];
static S_6_7: [u8; 3] = [105, 99, 101];
static S_6_8: [u8; 6] = [97, 116, 114, 105, 99, 101];
static S_6_9: [u8; 4] = [105, 99, 104, 101];
static S_6_10: [u8; 5] = [108, 111, 103, 105, 101];
static S_6_11: [u8; 5] = [97, 98, 105, 108, 101];
static S_6_12: [u8; 5] = [105, 98, 105, 108, 101];
static S_6_13: [u8; 6] = [117, 115, 105, 111, 110, 101];
static S_6_14: [u8; 6] = [97, 122, 105, 111, 110, 101];
static S_6_15: [u8; 6] = [117, 122, 105, 111, 110, 101];
static S_6_16: [u8; 5] = [97, 116, 111, 114, 101];
static S_6_17: [u8; 3] = [111, 115, 101];
static S_6_18: [u8; 4] = [97, 110, 116, 101];
static S_6_19: [u8; 5] = [109, 101, 110, 116, 101];
static S_6_20: [u8; 6] = [97, 109, 101, 110, 116, 101];
static S_6_21: [u8; 4] = [105, 115, 116, 101];
static S_6_22: [u8; 3] = [105, 118, 101];
static S_6_23: [u8; 4] = [97, 110, 122, 101];
static S_6_24: [u8; 4] = [101, 110, 122, 101];
static S_6_25: [u8; 3] = [105, 99, 105];
static S_6_26: [u8; 6] = [97, 116, 114, 105, 99, 105];
static S_6_27: [u8; 4] = [105, 99, 104, 105];
static S_6_28: [u8; 5] = [97, 98, 105, 108, 105];
static S_6_29: [u8; 5] = [105, 98, 105, 108, 105];
static S_6_30: [u8; 4] = [105, 115, 109, 105];
static S_6_31: [u8; 6] = [117, 115, 105, 111, 110, 105];
static S_6_32: [u8; 6] = [97, 122, 105, 111, 110, 105];
static S_6_33: [u8; 6] = [117, 122, 105, 111, 110, 105];
static S_6_34: [u8; 5] = [97, 116, 111, 114, 105];
static S_6_35: [u8; 3] = [111, 115, 105];
static S_6_36: [u8; 4] = [97, 110, 116, 105];
static S_6_37: [u8; 6] = [97, 109, 101, 110, 116, 105];
static S_6_38: [u8; 6] = [105, 109, 101, 110, 116, 105];
static S_6_39: [u8; 4] = [105, 115, 116, 105];
static S_6_40: [u8; 3] = [105, 118, 105];
static S_6_41: [u8; 3] = [105, 99, 111];
static S_6_42: [u8; 4] = [105, 115, 109, 111];
static S_6_43: [u8; 3] = [111, 115, 111];
static S_6_44: [u8; 6] = [97, 109, 101, 110, 116, 111];
static S_6_45: [u8; 6] = [105, 109, 101, 110, 116, 111];
static S_6_46: [u8; 3] = [105, 118, 111];
static S_6_47: [u8; 4] = [105, 116, 195, 160];
static S_6_48: [u8; 5] = [105, 115, 116, 195, 160];
static S_6_49: [u8; 5] = [105, 115, 116, 195, 168];
static S_6_50: [u8; 5] = [105, 115, 116, 195, 172];
static S_7_0: [u8; 4] = [105, 115, 99, 97];
static S_7_1: [u8; 4] = [101, 110, 100, 97];
static S_7_2: [u8; 3] = [97, 116, 97];
static S_7_3: [u8; 3] = [105, 116, 97];
static S_7_4: [u8; 3] = [117, 116, 97];
static S_7_5: [u8; 3] = [97, 118, 97];
static S_7_6: [u8; 3] = [101, 118, 97];
static S_7_7: [u8; 3] = [105, 118, 97];
static S_7_8: [u8; 6] = [101, 114, 101, 98, 98, 101];
static S_7_9: [u8; 6] = [105, 114, 101, 98, 98, 101];
static S_7_10: [u8; 4] = [105, 115, 99, 101];
static S_7_11: [u8; 4] = [101, 110, 100, 101];
static S_7_12: [u8; 3] = [97, 114, 101];
static S_7_13: [u8; 3] = [101, 114, 101];
static S_7_14: [u8; 3] = [105, 114, 101];
static S_7_15: [u8; 4] = [97, 115, 115, 101];
static S_7_16: [u8; 3] = [97, 116, 101];
static S_7_17: [u8; 5] = [97, 118, 97, 116, 101];
static S_7_18: [u8; 5] = [101, 118, 97, 116, 101];
static S_7_19: [u8; 5] = [105, 118, 97, 116, 101];
static S_7_20: [u8; 3] = [101, 116, 101];
static S_7_21: [u8; 5] = [101, 114, 101, 116, 101];
static S_7_22: [u8; 5] = [105, 114, 101, 116, 101];
static S_7_23: [u8; 3] = [105, 116, 101];
static S_7_24: [u8; 6] = [101, 114, 101, 115, 116, 101];
static S_7_25: [u8; 6] = [105, 114, 101, 115, 116, 101];
static S_7_26: [u8; 3] = [117, 116, 101];
static S_7_27: [u8; 4] = [101, 114, 97, 105];
static S_7_28: [u8; 4] = [105, 114, 97, 105];
static S_7_29: [u8; 4] = [105, 115, 99, 105];
static S_7_30: [u8; 4] = [101, 110, 100, 105];
static S_7_31: [u8; 4] = [101, 114, 101, 105];
static S_7_32: [u8; 4] = [105, 114, 101, 105];
static S_7_33: [u8; 4] = [97, 115, 115, 105];
static S_7_34: [u8; 3] = [97, 116, 105];
static S_7_35: [u8; 3] = [105, 116, 105];
static S_7_36: [u8; 6] = [101, 114, 101, 115, 116, 105];
static S_7_37: [u8; 6] = [105, 114, 101, 115, 116, 105];
static S_7_38: [u8; 3] = [117, 116, 105];
static S_7_39: [u8; 3] = [97, 118, 105];
static S_7_40: [u8; 3] = [101, 118, 105];
static S_7_41: [u8; 3] = [105, 118, 105];
static S_7_42: [u8; 4] = [105, 115, 99, 111];
static S_7_43: [u8; 4] = [97, 110, 100, 111];
static S_7_44: [u8; 4] = [101, 110, 100, 111];
static S_7_45: [u8; 4] = [89, 97, 109, 111];
static S_7_46: [u8; 4] = [105, 97, 109, 111];
static S_7_47: [u8; 5] = [97, 118, 97, 109, 111];
static S_7_48: [u8; 5] = [101, 118, 97, 109, 111];
static S_7_49: [u8; 5] = [105, 118, 97, 109, 111];
static S_7_50: [u8; 5] = [101, 114, 101, 109, 111];
static S_7_51: [u8; 5] = [105, 114, 101, 109, 111];
static S_7_52: [u8; 6] = [97, 115, 115, 105, 109, 111];
static S_7_53: [u8; 4] = [97, 109, 109, 111];
static S_7_54: [u8; 4] = [101, 109, 109, 111];
static S_7_55: [u8; 6] = [101, 114, 101, 109, 109, 111];
static S_7_56: [u8; 6] = [105, 114, 101, 109, 109, 111];
static S_7_57: [u8; 4] = [105, 109, 109, 111];
static S_7_58: [u8; 3] = [97, 110, 111];
static S_7_59: [u8; 6] = [105, 115, 99, 97, 110, 111];
static S_7_60: [u8; 5] = [97, 118, 97, 110, 111];
static S_7_61: [u8; 5] = [101, 118, 97, 110, 111];
static S_7_62: [u8; 5] = [105, 118, 97, 110, 111];
static S_7_63: [u8; 6] = [101, 114, 97, 110, 110, 111];
static S_7_64: [u8; 6] = [105, 114, 97, 110, 110, 111];
static S_7_65: [u8; 3] = [111, 110, 111];
static S_7_66: [u8; 6] = [105, 115, 99, 111, 110, 111];
static S_7_67: [u8; 5] = [97, 114, 111, 110, 111];
static S_7_68: [u8; 5] = [101, 114, 111, 110, 111];
static S_7_69: [u8; 5] = [105, 114, 111, 110, 111];
static S_7_70: [u8; 8] = [101, 114, 101, 98, 98, 101, 114, 111];
static S_7_71: [u8; 8] = [105, 114, 101, 98, 98, 101, 114, 111];
static S_7_72: [u8; 6] = [97, 115, 115, 101, 114, 111];
static S_7_73: [u8; 6] = [101, 115, 115, 101, 114, 111];
static S_7_74: [u8; 6] = [105, 115, 115, 101, 114, 111];
static S_7_75: [u8; 3] = [97, 116, 111];
static S_7_76: [u8; 3] = [105, 116, 111];
static S_7_77: [u8; 3] = [117, 116, 111];
static S_7_78: [u8; 3] = [97, 118, 111];
static S_7_79: [u8; 3] = [101, 118, 111];
static S_7_80: [u8; 3] = [105, 118, 111];
static S_7_81: [u8; 2] = [97, 114];
static S_7_82: [u8; 2] = [105, 114];
static S_7_83: [u8; 4] = [101, 114, 195, 160];
static S_7_84: [u8; 4] = [105, 114, 195, 160];
static S_7_85: [u8; 4] = [101, 114, 195, 178];
static S_7_86: [u8; 4] = [105, 114, 195, 178];
static G_V: [u8; 20] = [
    17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 128, 8, 2, 1,
];
static G_AEIO: [u8; 19] = [
    17, 65, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 128, 8, 2,
];
static G_CG: [u8; 1] = [17];
static A_0: [Among; 7] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: -1,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_4,
        substring_i: -4,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: -5,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: -6,
        result: 5,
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
static A_2: [Among; 37] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_4,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_7,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_8,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_9,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_10,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_11,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_12,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_13,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_14,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_15,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_16,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_17,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_18,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_19,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_20,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_21,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_22,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_23,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_24,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_25,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_26,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_27,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_28,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_29,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_30,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_31,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_32,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_33,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_34,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_35,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_36,
        substring_i: -5,
        result: -1,
        function: 0,
    },
];
static A_3: [Among; 5] = [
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_4: [Among; 4] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_4_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_4_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_4_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_5: [Among; 3] = [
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
        result: 1,
        function: 0,
    },
];
static A_6: [Among; 51] = [
    Among {
        s: &S_6_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_1,
        substring_i: 0,
        result: 3,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_4,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_6_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_6,
        substring_i: 0,
        result: 5,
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
        substring_i: -1,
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
        result: 3,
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
        result: 4,
        function: 0,
    },
    Among {
        s: &S_6_14,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_15,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_6_16,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_19,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_20,
        substring_i: -1,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_6_21,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_22,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_6_23,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_24,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_6_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_26,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_27,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_28,
        substring_i: 0,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_31,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_6_32,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_33,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_6_34,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_35,
        substring_i: 0,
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
        result: 6,
        function: 0,
    },
    Among {
        s: &S_6_38,
        substring_i: 0,
        result: 6,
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
        result: 9,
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
        result: 6,
        function: 0,
    },
    Among {
        s: &S_6_45,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_6_46,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_6_47,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_6_48,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_49,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_50,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_7: [Among; 87] = [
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
    Among {
        s: &S_7_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_17,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_18,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_19,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_20,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_21,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_22,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_23,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_24,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_26,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_27,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_28,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_29,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_30,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_31,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_32,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_33,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_34,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_35,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_36,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_37,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_38,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_39,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_40,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_41,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_42,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_43,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_44,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_45,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_46,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_47,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_48,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_49,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_50,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_51,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_52,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_53,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_54,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_55,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_56,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_57,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_58,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_59,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_60,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_61,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_62,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_63,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_64,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_65,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_66,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_67,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_68,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_69,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_70,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_71,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_72,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_73,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_74,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_75,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_76,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_77,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_78,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_79,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_80,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_81,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_82,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_83,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_84,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_85,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_86,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];

fn r_prelude(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    {
        v_1 = z.c;
        'l1: loop {
            v_2 = z.c;
            z.bra = z.c;
            among_var = find_among(z, &A_0, None);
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
                                ret = slice_from_s(z, 2, &S_2);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        4 => {
                            {
                                ret = slice_from_s(z, 2, &S_3);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        5 => {
                            {
                                ret = slice_from_s(z, 2, &S_4);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        6 => {
                            {
                                ret = slice_from_s(z, 2, &S_5);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
                        }
                        7 => {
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
            z.c = v_2;
            break 'l1;
        }
        z.c = v_1;
    }
    'l3: loop {
        v_3 = z.c;
        'lab1: {
            'l4: loop {
                v_4 = z.c;
                'lab2: {
                    if (in_grouping_u(z, &G_V, 97, 249, 0) != 0) {
                        break 'lab2;
                    }
                    z.bra = z.c;
                    'l5: loop {
                        v_5 = z.c;
                        'lab3: {
                            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 117)) {
                                break 'lab3;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            if (in_grouping_u(z, &G_V, 97, 249, 0) != 0) {
                                break 'lab3;
                            }
                            {
                                ret = slice_from_s(z, 1, &S_6);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l5;
                        }
                        z.c = v_5;
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 105)) {
                            break 'lab2;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        if (in_grouping_u(z, &G_V, 97, 249, 0) != 0) {
                            break 'lab2;
                        }
                        {
                            ret = slice_from_s(z, 1, &S_7);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l5;
                    }
                    z.c = v_4;
                    break 'l4;
                }
                z.c = v_4;
                {
                    ret = skip_utf8(&z.p, z.c, z.l, 1);
                    if (ret < 0) {
                        break 'lab1;
                    }
                    z.c = ret;
                }
            }
            continue 'l3;
        }
        z.c = v_3;
        break 'l3;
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
                    if (in_grouping_u(z, &G_V, 97, 249, 0) != 0) {
                        break 'lab1;
                    }
                    'l2: loop {
                        v_3 = z.c;
                        'lab2: {
                            if (out_grouping_u(z, &G_V, 97, 249, 0) != 0) {
                                break 'lab2;
                            }
                            {
                                ret = out_grouping_u(z, &G_V, 97, 249, 1);
                                if (ret < 0) {
                                    break 'lab2;
                                }
                                z.c += ret;
                            }
                            break 'l2;
                        }
                        z.c = v_3;
                        if (in_grouping_u(z, &G_V, 97, 249, 0) != 0) {
                            break 'lab1;
                        }
                        {
                            ret = in_grouping_u(z, &G_V, 97, 249, 1);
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
                'lab3: {
                    if !(eq_s(z, 5, &S_8) != 0) {
                        break 'lab3;
                    }
                    break 'l1;
                }
                z.c = v_2;
                if (out_grouping_u(z, &G_V, 97, 249, 0) != 0) {
                    break 'lab0;
                }
                'l3: loop {
                    v_4 = z.c;
                    'lab4: {
                        if (out_grouping_u(z, &G_V, 97, 249, 0) != 0) {
                            break 'lab4;
                        }
                        {
                            ret = out_grouping_u(z, &G_V, 97, 249, 1);
                            if (ret < 0) {
                                break 'lab4;
                            }
                            z.c += ret;
                        }
                        break 'l3;
                    }
                    z.c = v_4;
                    if (in_grouping_u(z, &G_V, 97, 249, 0) != 0) {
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
        'lab5: {
            {
                ret = out_grouping_u(z, &G_V, 97, 249, 1);
                if (ret < 0) {
                    break 'lab5;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 249, 1);
                if (ret < 0) {
                    break 'lab5;
                }
                z.c += ret;
            }
            z.x.i_p1 = z.c;
            {
                ret = out_grouping_u(z, &G_V, 97, 249, 1);
                if (ret < 0) {
                    break 'lab5;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 249, 1);
                if (ret < 0) {
                    break 'lab5;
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
        if ((z.c >= z.l)
            || (((z.p[(z.c + 0) as usize] as i32) != 73)
                && ((z.p[(z.c + 0) as usize] as i32) != 85)))
        {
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
                            ret = slice_from_s(z, 1, &S_9);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 1, &S_10);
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

fn r_attached_pronoun(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((33314 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    if !(find_among_b(z, &A_2, None) != 0) {
        return 0;
    }
    z.bra = z.c;
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 111) && ((z.p[(z.c - 1) as usize] as i32) != 114)))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_3, None);
    if !(among_var != 0) {
        return 0;
    }
    {
        ret = r_RV(z);
        if (ret <= 0) {
            return ret;
        }
    }
    'l1: {
        match among_var {
            1 => {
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
                    ret = slice_from_s(z, 1, &S_11);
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

fn r_standard_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_6, None);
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
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    v_1 = (z.l - z.c);
                    z.ket = z.c;
                    'lab0: {
                        if !(eq_s_b(z, 2, &S_12) != 0) {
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
                    ret = slice_from_s(z, 3, &S_13);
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
                    ret = slice_from_s(z, 1, &S_14);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = r_R2(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 4, &S_15);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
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
            7 => {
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
                    v_2 = (z.l - z.c);
                    z.ket = z.c;
                    'lab1: {
                        if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                            || !(((4722696 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                        {
                            z.c = (z.l - v_2);
                            break 'lab1;
                        }
                        among_var = find_among_b(z, &A_4, None);
                        if !(among_var != 0) {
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
                        'l2: {
                            match among_var {
                                1 => {
                                    z.ket = z.c;
                                    if !(eq_s_b(z, 2, &S_16) != 0) {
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
                                    break 'l2;
                                }
                                _ => {}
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
                    v_3 = (z.l - z.c);
                    z.ket = z.c;
                    'lab2: {
                        if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                            || !(((4198408 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                        {
                            z.c = (z.l - v_3);
                            break 'lab2;
                        }
                        if !(find_among_b(z, &A_5, None) != 0) {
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
            9 => {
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
                        if !(eq_s_b(z, 2, &S_17) != 0) {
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
                        z.ket = z.c;
                        if !(eq_s_b(z, 2, &S_18) != 0) {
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
        if !(find_among_b(z, &A_7, None) != 0) {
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

fn r_vowel_suffix(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        'lab0: {
            if (in_grouping_b_u(z, &G_AEIO, 97, 242, 0) != 0) {
                z.c = (z.l - v_1);
                break 'lab0;
            }
            z.bra = z.c;
            {
                ret = r_RV(z);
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
            z.ket = z.c;
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
                z.c = (z.l - v_1);
                break 'lab0;
            }
            z.c -= 1;
            z.bra = z.c;
            {
                ret = r_RV(z);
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
        }
    }
    {
        v_2 = (z.l - z.c);
        z.ket = z.c;
        'lab1: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 104)) {
                z.c = (z.l - v_2);
                break 'lab1;
            }
            z.c -= 1;
            z.bra = z.c;
            if (in_grouping_b_u(z, &G_CG, 99, 103, 0) != 0) {
                z.c = (z.l - v_2);
                break 'lab1;
            }
            {
                ret = r_RV(z);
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
        {
            ret = r_attached_pronoun(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        'lab0: {
            'l1: loop {
                v_4 = (z.l - z.c);
                'lab1: {
                    {
                        ret = r_standard_suffix(z);
                        if (ret == 0) {
                            break 'lab1;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l1;
                }
                z.c = (z.l - v_4);
                {
                    ret = r_verb_suffix(z);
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
        z.c = (z.l - v_3);
    }
    {
        v_5 = (z.l - z.c);
        {
            ret = r_vowel_suffix(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_5);
    }
    z.c = z.lb;
    {
        v_6 = z.c;
        {
            ret = r_postlude(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_6;
    }
    return 1;
}
