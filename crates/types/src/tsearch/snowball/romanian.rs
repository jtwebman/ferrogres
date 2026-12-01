//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_romanian.c`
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
    pub b_standard_suffix_removed: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 2] = [200, 153];
static S_1: [u8; 2] = [200, 155];
static S_2: [u8; 1] = [85];
static S_3: [u8; 1] = [73];
static S_4: [u8; 1] = [105];
static S_5: [u8; 1] = [117];
static S_6: [u8; 1] = [97];
static S_7: [u8; 1] = [101];
static S_8: [u8; 1] = [105];
static S_9: [u8; 2] = [97, 98];
static S_10: [u8; 1] = [105];
static S_11: [u8; 2] = [97, 116];
static S_12: [u8; 4] = [97, 200, 155, 105];
static S_13: [u8; 4] = [97, 98, 105, 108];
static S_14: [u8; 4] = [105, 98, 105, 108];
static S_15: [u8; 2] = [105, 118];
static S_16: [u8; 2] = [105, 99];
static S_17: [u8; 2] = [97, 116];
static S_18: [u8; 2] = [105, 116];
static S_19: [u8; 2] = [200, 155];
static S_20: [u8; 1] = [116];
static S_21: [u8; 3] = [105, 115, 116];
static S_0_0: [u8; 2] = [197, 159];
static S_0_1: [u8; 2] = [197, 163];
static S_1_1: [u8; 1] = [73];
static S_1_2: [u8; 1] = [85];
static S_2_0: [u8; 2] = [101, 97];
static S_2_1: [u8; 5] = [97, 200, 155, 105, 97];
static S_2_2: [u8; 3] = [97, 117, 97];
static S_2_3: [u8; 3] = [105, 117, 97];
static S_2_4: [u8; 5] = [97, 200, 155, 105, 101];
static S_2_5: [u8; 3] = [101, 108, 101];
static S_2_6: [u8; 3] = [105, 108, 101];
static S_2_7: [u8; 4] = [105, 105, 108, 101];
static S_2_8: [u8; 3] = [105, 101, 105];
static S_2_9: [u8; 4] = [97, 116, 101, 105];
static S_2_10: [u8; 2] = [105, 105];
static S_2_11: [u8; 4] = [117, 108, 117, 105];
static S_2_12: [u8; 2] = [117, 108];
static S_2_13: [u8; 4] = [101, 108, 111, 114];
static S_2_14: [u8; 4] = [105, 108, 111, 114];
static S_2_15: [u8; 5] = [105, 105, 108, 111, 114];
static S_3_0: [u8; 5] = [105, 99, 97, 108, 97];
static S_3_1: [u8; 5] = [105, 99, 105, 118, 97];
static S_3_2: [u8; 5] = [97, 116, 105, 118, 97];
static S_3_3: [u8; 5] = [105, 116, 105, 118, 97];
static S_3_4: [u8; 5] = [105, 99, 97, 108, 101];
static S_3_5: [u8; 7] = [97, 200, 155, 105, 117, 110, 101];
static S_3_6: [u8; 7] = [105, 200, 155, 105, 117, 110, 101];
static S_3_7: [u8; 6] = [97, 116, 111, 97, 114, 101];
static S_3_8: [u8; 6] = [105, 116, 111, 97, 114, 101];
static S_3_9: [u8; 7] = [196, 131, 116, 111, 97, 114, 101];
static S_3_10: [u8; 7] = [105, 99, 105, 116, 97, 116, 101];
static S_3_11: [u8; 9] = [97, 98, 105, 108, 105, 116, 97, 116, 101];
static S_3_12: [u8; 9] = [105, 98, 105, 108, 105, 116, 97, 116, 101];
static S_3_13: [u8; 7] = [105, 118, 105, 116, 97, 116, 101];
static S_3_14: [u8; 5] = [105, 99, 105, 118, 101];
static S_3_15: [u8; 5] = [97, 116, 105, 118, 101];
static S_3_16: [u8; 5] = [105, 116, 105, 118, 101];
static S_3_17: [u8; 5] = [105, 99, 97, 108, 105];
static S_3_18: [u8; 5] = [97, 116, 111, 114, 105];
static S_3_19: [u8; 7] = [105, 99, 97, 116, 111, 114, 105];
static S_3_20: [u8; 5] = [105, 116, 111, 114, 105];
static S_3_21: [u8; 6] = [196, 131, 116, 111, 114, 105];
static S_3_22: [u8; 7] = [105, 99, 105, 116, 97, 116, 105];
static S_3_23: [u8; 9] = [97, 98, 105, 108, 105, 116, 97, 116, 105];
static S_3_24: [u8; 7] = [105, 118, 105, 116, 97, 116, 105];
static S_3_25: [u8; 5] = [105, 99, 105, 118, 105];
static S_3_26: [u8; 5] = [97, 116, 105, 118, 105];
static S_3_27: [u8; 5] = [105, 116, 105, 118, 105];
static S_3_28: [u8; 7] = [105, 99, 105, 116, 196, 131, 105];
static S_3_29: [u8; 9] = [97, 98, 105, 108, 105, 116, 196, 131, 105];
static S_3_30: [u8; 7] = [105, 118, 105, 116, 196, 131, 105];
static S_3_31: [u8; 9] = [105, 99, 105, 116, 196, 131, 200, 155, 105];
static S_3_32: [u8; 11] = [97, 98, 105, 108, 105, 116, 196, 131, 200, 155, 105];
static S_3_33: [u8; 9] = [105, 118, 105, 116, 196, 131, 200, 155, 105];
static S_3_34: [u8; 4] = [105, 99, 97, 108];
static S_3_35: [u8; 4] = [97, 116, 111, 114];
static S_3_36: [u8; 6] = [105, 99, 97, 116, 111, 114];
static S_3_37: [u8; 4] = [105, 116, 111, 114];
static S_3_38: [u8; 5] = [196, 131, 116, 111, 114];
static S_3_39: [u8; 4] = [105, 99, 105, 118];
static S_3_40: [u8; 4] = [97, 116, 105, 118];
static S_3_41: [u8; 4] = [105, 116, 105, 118];
static S_3_42: [u8; 6] = [105, 99, 97, 108, 196, 131];
static S_3_43: [u8; 6] = [105, 99, 105, 118, 196, 131];
static S_3_44: [u8; 6] = [97, 116, 105, 118, 196, 131];
static S_3_45: [u8; 6] = [105, 116, 105, 118, 196, 131];
static S_4_0: [u8; 3] = [105, 99, 97];
static S_4_1: [u8; 5] = [97, 98, 105, 108, 97];
static S_4_2: [u8; 5] = [105, 98, 105, 108, 97];
static S_4_3: [u8; 4] = [111, 97, 115, 97];
static S_4_4: [u8; 3] = [97, 116, 97];
static S_4_5: [u8; 3] = [105, 116, 97];
static S_4_6: [u8; 4] = [97, 110, 116, 97];
static S_4_7: [u8; 4] = [105, 115, 116, 97];
static S_4_8: [u8; 3] = [117, 116, 97];
static S_4_9: [u8; 3] = [105, 118, 97];
static S_4_10: [u8; 2] = [105, 99];
static S_4_11: [u8; 3] = [105, 99, 101];
static S_4_12: [u8; 5] = [97, 98, 105, 108, 101];
static S_4_13: [u8; 5] = [105, 98, 105, 108, 101];
static S_4_14: [u8; 4] = [105, 115, 109, 101];
static S_4_15: [u8; 4] = [105, 117, 110, 101];
static S_4_16: [u8; 4] = [111, 97, 115, 101];
static S_4_17: [u8; 3] = [97, 116, 101];
static S_4_18: [u8; 5] = [105, 116, 97, 116, 101];
static S_4_19: [u8; 3] = [105, 116, 101];
static S_4_20: [u8; 4] = [97, 110, 116, 101];
static S_4_21: [u8; 4] = [105, 115, 116, 101];
static S_4_22: [u8; 3] = [117, 116, 101];
static S_4_23: [u8; 3] = [105, 118, 101];
static S_4_24: [u8; 3] = [105, 99, 105];
static S_4_25: [u8; 5] = [97, 98, 105, 108, 105];
static S_4_26: [u8; 5] = [105, 98, 105, 108, 105];
static S_4_27: [u8; 4] = [105, 117, 110, 105];
static S_4_28: [u8; 5] = [97, 116, 111, 114, 105];
static S_4_29: [u8; 3] = [111, 115, 105];
static S_4_30: [u8; 3] = [97, 116, 105];
static S_4_31: [u8; 5] = [105, 116, 97, 116, 105];
static S_4_32: [u8; 3] = [105, 116, 105];
static S_4_33: [u8; 4] = [97, 110, 116, 105];
static S_4_34: [u8; 4] = [105, 115, 116, 105];
static S_4_35: [u8; 3] = [117, 116, 105];
static S_4_36: [u8; 5] = [105, 200, 153, 116, 105];
static S_4_37: [u8; 3] = [105, 118, 105];
static S_4_38: [u8; 5] = [105, 116, 196, 131, 105];
static S_4_39: [u8; 4] = [111, 200, 153, 105];
static S_4_40: [u8; 7] = [105, 116, 196, 131, 200, 155, 105];
static S_4_41: [u8; 4] = [97, 98, 105, 108];
static S_4_42: [u8; 4] = [105, 98, 105, 108];
static S_4_43: [u8; 3] = [105, 115, 109];
static S_4_44: [u8; 4] = [97, 116, 111, 114];
static S_4_45: [u8; 2] = [111, 115];
static S_4_46: [u8; 2] = [97, 116];
static S_4_47: [u8; 2] = [105, 116];
static S_4_48: [u8; 3] = [97, 110, 116];
static S_4_49: [u8; 3] = [105, 115, 116];
static S_4_50: [u8; 2] = [117, 116];
static S_4_51: [u8; 2] = [105, 118];
static S_4_52: [u8; 4] = [105, 99, 196, 131];
static S_4_53: [u8; 6] = [97, 98, 105, 108, 196, 131];
static S_4_54: [u8; 6] = [105, 98, 105, 108, 196, 131];
static S_4_55: [u8; 5] = [111, 97, 115, 196, 131];
static S_4_56: [u8; 4] = [97, 116, 196, 131];
static S_4_57: [u8; 4] = [105, 116, 196, 131];
static S_4_58: [u8; 5] = [97, 110, 116, 196, 131];
static S_4_59: [u8; 5] = [105, 115, 116, 196, 131];
static S_4_60: [u8; 4] = [117, 116, 196, 131];
static S_4_61: [u8; 4] = [105, 118, 196, 131];
static S_5_0: [u8; 2] = [101, 97];
static S_5_1: [u8; 2] = [105, 97];
static S_5_2: [u8; 3] = [101, 115, 99];
static S_5_3: [u8; 4] = [196, 131, 115, 99];
static S_5_4: [u8; 3] = [105, 110, 100];
static S_5_5: [u8; 4] = [195, 162, 110, 100];
static S_5_6: [u8; 3] = [97, 114, 101];
static S_5_7: [u8; 3] = [101, 114, 101];
static S_5_8: [u8; 3] = [105, 114, 101];
static S_5_9: [u8; 4] = [195, 162, 114, 101];
static S_5_10: [u8; 2] = [115, 101];
static S_5_11: [u8; 3] = [97, 115, 101];
static S_5_12: [u8; 4] = [115, 101, 115, 101];
static S_5_13: [u8; 3] = [105, 115, 101];
static S_5_14: [u8; 3] = [117, 115, 101];
static S_5_15: [u8; 4] = [195, 162, 115, 101];
static S_5_16: [u8; 5] = [101, 200, 153, 116, 101];
static S_5_17: [u8; 6] = [196, 131, 200, 153, 116, 101];
static S_5_18: [u8; 3] = [101, 122, 101];
static S_5_19: [u8; 2] = [97, 105];
static S_5_20: [u8; 3] = [101, 97, 105];
static S_5_21: [u8; 3] = [105, 97, 105];
static S_5_22: [u8; 3] = [115, 101, 105];
static S_5_23: [u8; 5] = [101, 200, 153, 116, 105];
static S_5_24: [u8; 6] = [196, 131, 200, 153, 116, 105];
static S_5_25: [u8; 2] = [117, 105];
static S_5_26: [u8; 3] = [101, 122, 105];
static S_5_27: [u8; 4] = [97, 200, 153, 105];
static S_5_28: [u8; 5] = [115, 101, 200, 153, 105];
static S_5_29: [u8; 6] = [97, 115, 101, 200, 153, 105];
static S_5_30: [u8; 7] = [115, 101, 115, 101, 200, 153, 105];
static S_5_31: [u8; 6] = [105, 115, 101, 200, 153, 105];
static S_5_32: [u8; 6] = [117, 115, 101, 200, 153, 105];
static S_5_33: [u8; 7] = [195, 162, 115, 101, 200, 153, 105];
static S_5_34: [u8; 4] = [105, 200, 153, 105];
static S_5_35: [u8; 4] = [117, 200, 153, 105];
static S_5_36: [u8; 5] = [195, 162, 200, 153, 105];
static S_5_37: [u8; 4] = [97, 200, 155, 105];
static S_5_38: [u8; 5] = [101, 97, 200, 155, 105];
static S_5_39: [u8; 5] = [105, 97, 200, 155, 105];
static S_5_40: [u8; 4] = [101, 200, 155, 105];
static S_5_41: [u8; 4] = [105, 200, 155, 105];
static S_5_42: [u8; 7] = [97, 114, 196, 131, 200, 155, 105];
static S_5_43: [u8; 8] = [115, 101, 114, 196, 131, 200, 155, 105];
static S_5_44: [u8; 9] = [97, 115, 101, 114, 196, 131, 200, 155, 105];
static S_5_45: [u8; 10] = [115, 101, 115, 101, 114, 196, 131, 200, 155, 105];
static S_5_46: [u8; 9] = [105, 115, 101, 114, 196, 131, 200, 155, 105];
static S_5_47: [u8; 9] = [117, 115, 101, 114, 196, 131, 200, 155, 105];
static S_5_48: [u8; 10] = [195, 162, 115, 101, 114, 196, 131, 200, 155, 105];
static S_5_49: [u8; 7] = [105, 114, 196, 131, 200, 155, 105];
static S_5_50: [u8; 7] = [117, 114, 196, 131, 200, 155, 105];
static S_5_51: [u8; 8] = [195, 162, 114, 196, 131, 200, 155, 105];
static S_5_52: [u8; 5] = [195, 162, 200, 155, 105];
static S_5_53: [u8; 3] = [195, 162, 105];
static S_5_54: [u8; 2] = [97, 109];
static S_5_55: [u8; 3] = [101, 97, 109];
static S_5_56: [u8; 3] = [105, 97, 109];
static S_5_57: [u8; 2] = [101, 109];
static S_5_58: [u8; 4] = [97, 115, 101, 109];
static S_5_59: [u8; 5] = [115, 101, 115, 101, 109];
static S_5_60: [u8; 4] = [105, 115, 101, 109];
static S_5_61: [u8; 4] = [117, 115, 101, 109];
static S_5_62: [u8; 5] = [195, 162, 115, 101, 109];
static S_5_63: [u8; 2] = [105, 109];
static S_5_64: [u8; 3] = [196, 131, 109];
static S_5_65: [u8; 5] = [97, 114, 196, 131, 109];
static S_5_66: [u8; 6] = [115, 101, 114, 196, 131, 109];
static S_5_67: [u8; 7] = [97, 115, 101, 114, 196, 131, 109];
static S_5_68: [u8; 8] = [115, 101, 115, 101, 114, 196, 131, 109];
static S_5_69: [u8; 7] = [105, 115, 101, 114, 196, 131, 109];
static S_5_70: [u8; 7] = [117, 115, 101, 114, 196, 131, 109];
static S_5_71: [u8; 8] = [195, 162, 115, 101, 114, 196, 131, 109];
static S_5_72: [u8; 5] = [105, 114, 196, 131, 109];
static S_5_73: [u8; 5] = [117, 114, 196, 131, 109];
static S_5_74: [u8; 6] = [195, 162, 114, 196, 131, 109];
static S_5_75: [u8; 3] = [195, 162, 109];
static S_5_76: [u8; 2] = [97, 117];
static S_5_77: [u8; 3] = [101, 97, 117];
static S_5_78: [u8; 3] = [105, 97, 117];
static S_5_79: [u8; 4] = [105, 110, 100, 117];
static S_5_80: [u8; 5] = [195, 162, 110, 100, 117];
static S_5_81: [u8; 2] = [101, 122];
static S_5_82: [u8; 6] = [101, 97, 115, 99, 196, 131];
static S_5_83: [u8; 4] = [97, 114, 196, 131];
static S_5_84: [u8; 5] = [115, 101, 114, 196, 131];
static S_5_85: [u8; 6] = [97, 115, 101, 114, 196, 131];
static S_5_86: [u8; 7] = [115, 101, 115, 101, 114, 196, 131];
static S_5_87: [u8; 6] = [105, 115, 101, 114, 196, 131];
static S_5_88: [u8; 6] = [117, 115, 101, 114, 196, 131];
static S_5_89: [u8; 7] = [195, 162, 115, 101, 114, 196, 131];
static S_5_90: [u8; 4] = [105, 114, 196, 131];
static S_5_91: [u8; 4] = [117, 114, 196, 131];
static S_5_92: [u8; 5] = [195, 162, 114, 196, 131];
static S_5_93: [u8; 5] = [101, 97, 122, 196, 131];
static S_6_0: [u8; 1] = [97];
static S_6_1: [u8; 1] = [101];
static S_6_2: [u8; 2] = [105, 101];
static S_6_3: [u8; 1] = [105];
static S_6_4: [u8; 2] = [196, 131];
static G_V: [u8; 21] = [
    17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 32, 0, 0, 4,
];
static A_0: [Among; 2] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: 0,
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
static A_2: [Among; 16] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_4,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_6,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_7,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_8,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_9,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_2_10,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_13,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_14,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_15,
        substring_i: -1,
        result: 4,
        function: 0,
    },
];
static A_3: [Among; 46] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_5,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_6,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_7,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_8,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_10,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_12,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_13,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_14,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_15,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_16,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_17,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_18,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_19,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_20,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_21,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_22,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_23,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_24,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_25,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_26,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_27,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_28,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_29,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_30,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_31,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_32,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_33,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_34,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_35,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_36,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_37,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_38,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_39,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_40,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_41,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_42,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_43,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_44,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_45,
        substring_i: 0,
        result: 6,
        function: 0,
    },
];
static A_4: [Among; 62] = [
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
    Among {
        s: &S_4_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_7,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_14,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_15,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_18,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_19,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_20,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_21,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_22,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_23,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_24,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_26,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_27,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_28,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_29,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_30,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_31,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_32,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_33,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_34,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_35,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_36,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_37,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_38,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_39,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_40,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_41,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_42,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_43,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_44,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_45,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_46,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_47,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_48,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_49,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_50,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_51,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_52,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_53,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_54,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_55,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_56,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_57,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_58,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_59,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_60,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_61,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_5: [Among; 94] = [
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
    Among {
        s: &S_5_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_4,
        substring_i: 0,
        result: 1,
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
        result: 1,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_11,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_12,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_13,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_14,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_15,
        substring_i: -5,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_21,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_22,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_23,
        substring_i: 0,
        result: 1,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_27,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_28,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_29,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_30,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_31,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_32,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_33,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_34,
        substring_i: 0,
        result: 1,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_38,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_39,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_40,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_41,
        substring_i: 0,
        result: 2,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_44,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_45,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_46,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_47,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_48,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_49,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_50,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_51,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_52,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_53,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_54,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_55,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_56,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_57,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_58,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_59,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_60,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_61,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_62,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_63,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_64,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_65,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_66,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_67,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_68,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_69,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_70,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_71,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_72,
        substring_i: -8,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_73,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_74,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_75,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_76,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_77,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_78,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_79,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_80,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_81,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_82,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_83,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_84,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_85,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_86,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_87,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_88,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_89,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_90,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_91,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_92,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_93,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_6: [Among; 5] = [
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
        substring_i: -1,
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
        result: 1,
        function: 0,
    },
];

fn r_norm(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    {
        v_1 = z.c;
        'l1: loop {
            v_2 = z.c;
            'lab1: {
                'l2: loop {
                    v_3 = z.c;
                    z.bra = z.c;
                    'lab2: {
                        if (((z.c + 1) >= z.l)
                            || (((z.p[(z.c + 1) as usize] as i32) != 159)
                                && ((z.p[(z.c + 1) as usize] as i32) != 163)))
                        {
                            break 'lab2;
                        }
                        among_var = find_among(z, &A_0, None);
                        if !(among_var != 0) {
                            break 'lab2;
                        }
                        z.ket = z.c;
                        'l3: {
                            match among_var {
                                1 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_0);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                2 => {
                                    {
                                        ret = slice_from_s(z, 2, &S_1);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                _ => {}
                            }
                        }
                        z.c = v_3;
                        break 'l2;
                    }
                    z.c = v_3;
                    {
                        ret = skip_utf8(&z.p, z.c, z.l, 1);
                        if (ret < 0) {
                            break 'lab1;
                        }
                        z.c = ret;
                    }
                }
                continue 'l1;
            }
            z.c = v_2;
            break 'l1;
        }
        z.c = v_1;
    }
    return 1;
}

fn r_prelude(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    'l1: loop {
        v_1 = z.c;
        'lab0: {
            'l2: loop {
                v_2 = z.c;
                'lab1: {
                    if (in_grouping_u(z, &G_V, 97, 259, 0) != 0) {
                        break 'lab1;
                    }
                    z.bra = z.c;
                    'l3: loop {
                        v_3 = z.c;
                        'lab2: {
                            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 117)) {
                                break 'lab2;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            if (in_grouping_u(z, &G_V, 97, 259, 0) != 0) {
                                break 'lab2;
                            }
                            {
                                ret = slice_from_s(z, 1, &S_2);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l3;
                        }
                        z.c = v_3;
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 105)) {
                            break 'lab1;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        if (in_grouping_u(z, &G_V, 97, 259, 0) != 0) {
                            break 'lab1;
                        }
                        {
                            ret = slice_from_s(z, 1, &S_3);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l3;
                    }
                    z.c = v_2;
                    break 'l2;
                }
                z.c = v_2;
                {
                    ret = skip_utf8(&z.p, z.c, z.l, 1);
                    if (ret < 0) {
                        break 'lab0;
                    }
                    z.c = ret;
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
                    if (in_grouping_u(z, &G_V, 97, 259, 0) != 0) {
                        break 'lab1;
                    }
                    'l2: loop {
                        v_3 = z.c;
                        'lab2: {
                            if (out_grouping_u(z, &G_V, 97, 259, 0) != 0) {
                                break 'lab2;
                            }
                            {
                                ret = out_grouping_u(z, &G_V, 97, 259, 1);
                                if (ret < 0) {
                                    break 'lab2;
                                }
                                z.c += ret;
                            }
                            break 'l2;
                        }
                        z.c = v_3;
                        if (in_grouping_u(z, &G_V, 97, 259, 0) != 0) {
                            break 'lab1;
                        }
                        {
                            ret = in_grouping_u(z, &G_V, 97, 259, 1);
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
                if (out_grouping_u(z, &G_V, 97, 259, 0) != 0) {
                    break 'lab0;
                }
                'l3: loop {
                    v_4 = z.c;
                    'lab3: {
                        if (out_grouping_u(z, &G_V, 97, 259, 0) != 0) {
                            break 'lab3;
                        }
                        {
                            ret = out_grouping_u(z, &G_V, 97, 259, 1);
                            if (ret < 0) {
                                break 'lab3;
                            }
                            z.c += ret;
                        }
                        break 'l3;
                    }
                    z.c = v_4;
                    if (in_grouping_u(z, &G_V, 97, 259, 0) != 0) {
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
                ret = out_grouping_u(z, &G_V, 97, 259, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 259, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            z.x.i_p1 = z.c;
            {
                ret = out_grouping_u(z, &G_V, 97, 259, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 259, 1);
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
                            ret = slice_from_s(z, 1, &S_4);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 1, &S_5);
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

fn r_step_0(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((266786 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_2, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = r_R1(z);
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
                    ret = slice_from_s(z, 1, &S_6);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 1, &S_7);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 1, &S_8);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if !(eq_s_b(z, 2, &S_9) != 0) {
                            break 'lab0;
                        }
                        return 0;
                    }
                    z.c = (z.l - v_1);
                }
                {
                    ret = slice_from_s(z, 1, &S_10);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = slice_from_s(z, 2, &S_11);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            7 => {
                {
                    ret = slice_from_s(z, 4, &S_12);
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

fn r_combo_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        among_var = find_among_b(z, &A_3, None);
        if !(among_var != 0) {
            return 0;
        }
        z.bra = z.c;
        {
            ret = r_R1(z);
            if (ret <= 0) {
                return ret;
            }
        }
        'l1: {
            match among_var {
                1 => {
                    {
                        ret = slice_from_s(z, 4, &S_13);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l1;
                }
                2 => {
                    {
                        ret = slice_from_s(z, 4, &S_14);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l1;
                }
                3 => {
                    {
                        ret = slice_from_s(z, 2, &S_15);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l1;
                }
                4 => {
                    {
                        ret = slice_from_s(z, 2, &S_16);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l1;
                }
                5 => {
                    {
                        ret = slice_from_s(z, 2, &S_17);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l1;
                }
                6 => {
                    {
                        ret = slice_from_s(z, 2, &S_18);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l1;
                }
                _ => {}
            }
        }
        z.x.b_standard_suffix_removed = 1;
        z.c = (z.l - v_1);
    }
    return 1;
}

fn r_standard_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.x.b_standard_suffix_removed = 0;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            {
                ret = r_combo_suffix(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            continue 'l1;
        }
        z.c = (z.l - v_1);
        break 'l1;
    }
    z.ket = z.c;
    among_var = find_among_b(z, &A_4, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = r_R2(z);
        if (ret <= 0) {
            return ret;
        }
    }
    'l2: {
        match among_var {
            1 => {
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l2;
            }
            2 => {
                if !(eq_s_b(z, 2, &S_19) != 0) {
                    return 0;
                }
                z.bra = z.c;
                {
                    ret = slice_from_s(z, 1, &S_20);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l2;
            }
            3 => {
                {
                    ret = slice_from_s(z, 3, &S_21);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l2;
            }
            _ => {}
        }
    }
    z.x.b_standard_suffix_removed = 1;
    return 1;
}

fn r_verb_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        if (z.c < z.x.i_pV) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_pV;
        z.ket = z.c;
        among_var = find_among_b(z, &A_5, None);
        if !(among_var != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        'l1: {
            match among_var {
                1 => {
                    'l2: loop {
                        v_2 = (z.l - z.c);
                        'lab0: {
                            if (out_grouping_b_u(z, &G_V, 97, 259, 0) != 0) {
                                break 'lab0;
                            }
                            break 'l2;
                        }
                        z.c = (z.l - v_2);
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 117)) {
                            z.lb = v_1;
                            return 0;
                        }
                        z.c -= 1;
                        break 'l2;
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
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l1;
                }
                _ => {}
            }
        }
        z.lb = v_1;
    }
    return 1;
}

fn r_vowel_suffix(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_6, None) != 0) {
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

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    {
        ret = r_norm(z);
        if (ret < 0) {
            return ret;
        }
    }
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
            ret = r_step_0(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        {
            ret = r_standard_suffix(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        'lab0: {
            'l1: loop {
                v_5 = (z.l - z.c);
                'lab1: {
                    if !(z.x.b_standard_suffix_removed != 0) {
                        break 'lab1;
                    }
                    break 'l1;
                }
                z.c = (z.l - v_5);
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
        z.c = (z.l - v_4);
    }
    {
        v_6 = (z.l - z.c);
        {
            ret = r_vowel_suffix(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_6);
    }
    z.c = z.lb;
    {
        v_7 = z.c;
        {
            ret = r_postlude(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_7;
    }
    return 1;
}
