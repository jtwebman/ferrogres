//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_dutch.c`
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
    pub b_GE_removed: i32,
    pub s_ch: Vec<u8>,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 2] = [105, 106];
static S_1: [u8; 2] = [105, 106];
static S_2: [u8; 2] = [105, 106];
static S_3: [u8; 4] = [101, 195, 171, 101];
static S_4: [u8; 3] = [105, 101, 101];
static S_5: [u8; 2] = [105, 101];
static S_6: [u8; 2] = [97, 114];
static S_7: [u8; 2] = [101, 114];
static S_8: [u8; 1] = [101];
static S_9: [u8; 2] = [195, 169];
static S_10: [u8; 2] = [97, 117];
static S_11: [u8; 3] = [104, 101, 100];
static S_12: [u8; 4] = [104, 101, 105, 100];
static S_13: [u8; 2] = [110, 100];
static S_14: [u8; 2] = [110, 100];
static S_15: [u8; 2] = [39, 116];
static S_16: [u8; 2] = [101, 116];
static S_17: [u8; 3] = [114, 110, 116];
static S_18: [u8; 2] = [114, 110];
static S_19: [u8; 3] = [105, 110, 107];
static S_20: [u8; 3] = [105, 110, 103];
static S_21: [u8; 2] = [109, 112];
static S_22: [u8; 1] = [109];
static S_23: [u8; 1] = [103];
static S_24: [u8; 4] = [108, 105, 106, 107];
static S_25: [u8; 4] = [105, 115, 99, 104];
static S_26: [u8; 1] = [116];
static S_27: [u8; 1] = [115];
static S_28: [u8; 1] = [114];
static S_29: [u8; 1] = [108];
static S_30: [u8; 2] = [101, 110];
static S_31: [u8; 3] = [105, 101, 102];
static S_32: [u8; 3] = [101, 101, 114];
static S_33: [u8; 1] = [114];
static S_34: [u8; 3] = [105, 108, 100];
static S_35: [u8; 2] = [101, 114];
static S_36: [u8; 3] = [97, 97, 114];
static S_37: [u8; 1] = [102];
static S_38: [u8; 1] = [103];
static S_39: [u8; 1] = [116];
static S_40: [u8; 1] = [100];
static S_41: [u8; 2] = [105, 101];
static S_42: [u8; 3] = [101, 101, 114];
static S_43: [u8; 1] = [110];
static S_44: [u8; 1] = [108];
static S_45: [u8; 1] = [114];
static S_46: [u8; 4] = [116, 101, 101, 114];
static S_47: [u8; 4] = [108, 105, 106, 107];
static S_48: [u8; 3] = [105, 110, 110];
static S_49: [u8; 1] = [107];
static S_50: [u8; 1] = [102];
static S_51: [u8; 1] = [112];
static S_52: [u8; 1] = [98];
static S_53: [u8; 1] = [99];
static S_54: [u8; 1] = [100];
static S_55: [u8; 1] = [102];
static S_56: [u8; 1] = [103];
static S_57: [u8; 1] = [104];
static S_58: [u8; 1] = [106];
static S_59: [u8; 1] = [107];
static S_60: [u8; 1] = [108];
static S_61: [u8; 1] = [109];
static S_62: [u8; 1] = [110];
static S_63: [u8; 1] = [112];
static S_64: [u8; 1] = [113];
static S_65: [u8; 1] = [114];
static S_66: [u8; 1] = [115];
static S_67: [u8; 1] = [116];
static S_68: [u8; 1] = [118];
static S_69: [u8; 1] = [119];
static S_70: [u8; 1] = [120];
static S_71: [u8; 1] = [122];
static S_72: [u8; 2] = [105, 110];
static S_73: [u8; 1] = [110];
static S_74: [u8; 2] = [101, 110];
static S_75: [u8; 2] = [103, 101];
static S_76: [u8; 2] = [105, 106];
static S_77: [u8; 2] = [105, 106];
static S_78: [u8; 1] = [101];
static S_79: [u8; 1] = [105];
static S_80: [u8; 2] = [103, 101];
static S_81: [u8; 2] = [105, 106];
static S_82: [u8; 2] = [105, 106];
static S_83: [u8; 1] = [101];
static S_84: [u8; 1] = [105];
static S_85: [u8; 2] = [105, 106];
static S_86: [u8; 2] = [105, 106];
static S_0_0: [u8; 1] = [97];
static S_0_1: [u8; 1] = [101];
static S_0_2: [u8; 1] = [111];
static S_0_3: [u8; 1] = [117];
static S_0_4: [u8; 2] = [195, 160];
static S_0_5: [u8; 2] = [195, 161];
static S_0_6: [u8; 2] = [195, 162];
static S_0_7: [u8; 2] = [195, 164];
static S_0_8: [u8; 2] = [195, 168];
static S_0_9: [u8; 2] = [195, 169];
static S_0_10: [u8; 2] = [195, 170];
static S_0_11: [u8; 3] = [101, 195, 171];
static S_0_12: [u8; 3] = [105, 195, 171];
static S_0_13: [u8; 2] = [195, 178];
static S_0_14: [u8; 2] = [195, 179];
static S_0_15: [u8; 2] = [195, 180];
static S_0_16: [u8; 2] = [195, 182];
static S_0_17: [u8; 2] = [195, 185];
static S_0_18: [u8; 2] = [195, 186];
static S_0_19: [u8; 2] = [195, 187];
static S_0_20: [u8; 2] = [195, 188];
static S_1_0: [u8; 3] = [110, 100, 101];
static S_1_1: [u8; 2] = [101, 110];
static S_1_2: [u8; 1] = [115];
static S_1_3: [u8; 2] = [39, 115];
static S_1_4: [u8; 2] = [101, 115];
static S_1_5: [u8; 3] = [105, 101, 115];
static S_1_6: [u8; 3] = [97, 117, 115];
static S_1_7: [u8; 3] = [195, 169, 115];
static S_2_0: [u8; 2] = [100, 101];
static S_2_1: [u8; 2] = [103, 101];
static S_2_2: [u8; 5] = [105, 115, 99, 104, 101];
static S_2_3: [u8; 2] = [106, 101];
static S_2_4: [u8; 5] = [108, 105, 106, 107, 101];
static S_2_5: [u8; 2] = [108, 101];
static S_2_6: [u8; 3] = [101, 110, 101];
static S_2_7: [u8; 2] = [114, 101];
static S_2_8: [u8; 2] = [115, 101];
static S_2_9: [u8; 2] = [116, 101];
static S_2_10: [u8; 4] = [105, 101, 118, 101];
static S_3_0: [u8; 4] = [104, 101, 105, 100];
static S_3_1: [u8; 3] = [102, 105, 101];
static S_3_2: [u8; 3] = [103, 105, 101];
static S_3_3: [u8; 4] = [97, 116, 105, 101];
static S_3_4: [u8; 4] = [105, 115, 109, 101];
static S_3_5: [u8; 3] = [105, 110, 103];
static S_3_6: [u8; 4] = [97, 114, 105, 106];
static S_3_7: [u8; 4] = [101, 114, 105, 106];
static S_3_8: [u8; 3] = [115, 101, 108];
static S_3_9: [u8; 4] = [114, 100, 101, 114];
static S_3_10: [u8; 4] = [115, 116, 101, 114];
static S_3_11: [u8; 5] = [105, 116, 101, 105, 116];
static S_3_12: [u8; 3] = [100, 115, 116];
static S_3_13: [u8; 3] = [116, 115, 116];
static S_4_0: [u8; 3] = [101, 110, 100];
static S_4_1: [u8; 5] = [97, 116, 105, 101, 102];
static S_4_2: [u8; 4] = [101, 114, 105, 103];
static S_4_3: [u8; 6] = [97, 99, 104, 116, 105, 103];
static S_4_4: [u8; 6] = [105, 111, 110, 101, 101, 108];
static S_4_5: [u8; 4] = [98, 97, 97, 114];
static S_4_6: [u8; 4] = [108, 97, 97, 114];
static S_4_7: [u8; 4] = [110, 97, 97, 114];
static S_4_8: [u8; 4] = [114, 97, 97, 114];
static S_4_9: [u8; 6] = [101, 114, 105, 103, 101, 114];
static S_4_10: [u8; 8] = [97, 99, 104, 116, 105, 103, 101, 114];
static S_4_11: [u8; 6] = [108, 105, 106, 107, 101, 114];
static S_4_12: [u8; 4] = [116, 97, 110, 116];
static S_4_13: [u8; 6] = [101, 114, 105, 103, 115, 116];
static S_4_14: [u8; 8] = [97, 99, 104, 116, 105, 103, 115, 116];
static S_4_15: [u8; 6] = [108, 105, 106, 107, 115, 116];
static S_5_0: [u8; 2] = [105, 103];
static S_5_1: [u8; 4] = [105, 103, 101, 114];
static S_5_2: [u8; 4] = [105, 103, 115, 116];
static S_6_0: [u8; 2] = [102, 116];
static S_6_1: [u8; 2] = [107, 116];
static S_6_2: [u8; 2] = [112, 116];
static S_7_0: [u8; 2] = [98, 98];
static S_7_1: [u8; 2] = [99, 99];
static S_7_2: [u8; 2] = [100, 100];
static S_7_3: [u8; 2] = [102, 102];
static S_7_4: [u8; 2] = [103, 103];
static S_7_5: [u8; 2] = [104, 104];
static S_7_6: [u8; 2] = [106, 106];
static S_7_7: [u8; 2] = [107, 107];
static S_7_8: [u8; 2] = [108, 108];
static S_7_9: [u8; 2] = [109, 109];
static S_7_10: [u8; 2] = [110, 110];
static S_7_11: [u8; 2] = [112, 112];
static S_7_12: [u8; 2] = [113, 113];
static S_7_13: [u8; 2] = [114, 114];
static S_7_14: [u8; 2] = [115, 115];
static S_7_15: [u8; 2] = [116, 116];
static S_7_16: [u8; 1] = [118];
static S_7_17: [u8; 2] = [118, 118];
static S_7_18: [u8; 2] = [119, 119];
static S_7_19: [u8; 2] = [120, 120];
static S_7_20: [u8; 1] = [122];
static S_7_21: [u8; 2] = [122, 122];
static S_8_0: [u8; 1] = [100];
static S_8_1: [u8; 1] = [116];
static S_9_1: [u8; 3] = [101, 102, 116];
static S_9_2: [u8; 3] = [118, 97, 97];
static S_9_3: [u8; 3] = [118, 97, 108];
static S_9_4: [u8; 4] = [118, 97, 108, 105];
static S_9_5: [u8; 4] = [118, 97, 114, 101];
static S_10_0: [u8; 2] = [195, 171];
static S_10_1: [u8; 2] = [195, 175];
static S_11_0: [u8; 2] = [195, 171];
static S_11_1: [u8; 2] = [195, 175];
static G_E: [u8; 17] = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 120];
static G_AIOU: [u8; 20] = [
    1, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 11, 120, 46, 15,
];
static G_AEIOU: [u8; 20] = [
    17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 139, 127, 46, 15,
];
static G_V: [u8; 20] = [
    17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 139, 127, 46, 15,
];
static G_V_WX: [u8; 20] = [
    17, 65, 208, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 139, 127, 46, 15,
];
static A_0: [Among; 21] = [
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
    Among {
        s: &S_0_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_9,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_10,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_11,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_0_12,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_0_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_19,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_20,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_1: [Among; 8] = [
    Among {
        s: &S_1_0,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_3,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_4,
        substring_i: -2,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_1_5,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_1_6,
        substring_i: -4,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_1_7,
        substring_i: -5,
        result: 5,
        function: 0,
    },
];
static A_2: [Among; 11] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_4,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_2_6,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_2_7,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_2_8,
        substring_i: 0,
        result: 7,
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
        result: 11,
        function: 0,
    },
];
static A_3: [Among; 14] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: 0,
        result: 5,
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
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_10,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_11,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_12,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_3_13,
        substring_i: 0,
        result: 9,
        function: 0,
    },
];
static A_4: [Among; 16] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_4_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_2,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_4_3,
        substring_i: 0,
        result: 3,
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
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_6,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_4_7,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_8,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_4_9,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_4_10,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_4_11,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_4_12,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_4_13,
        substring_i: 0,
        result: 9,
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
        result: 8,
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
static A_6: [Among; 3] = [
    Among {
        s: &S_6_0,
        substring_i: 0,
        result: 2,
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
        result: 3,
        function: 0,
    },
];
static A_7: [Among; 22] = [
    Among {
        s: &S_7_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_2,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_3,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_7_4,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_7_5,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_7_6,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_7_7,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_7_8,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_7_9,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_7_10,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_7_11,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_7_12,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_7_13,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_7_14,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_7_15,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_7_16,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_7_17,
        substring_i: -1,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_7_18,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_7_19,
        substring_i: 0,
        result: 19,
        function: 0,
    },
    Among {
        s: &S_7_20,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_7_21,
        substring_i: -1,
        result: 20,
        function: 0,
    },
];
static A_8: [Among; 2] = [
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
];
static A_9: [Among; 6] = [
    Among {
        s: &[],
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_2,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_3,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_4,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_5,
        substring_i: -5,
        result: 1,
        function: 0,
    },
];
static A_10: [Among; 2] = [
    Among {
        s: &S_10_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_11: [Among; 2] = [
    Among {
        s: &S_11_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_11_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];

fn r_R1(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= z.c) as i32);
}

fn r_R2(z: &mut Z) -> i32 {
    return ((z.x.i_p2 <= z.c) as i32);
}

fn r_V(z: &mut Z) -> i32 {
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        v_1 = (z.l - z.c);
        'l1: loop {
            v_2 = (z.l - z.c);
            'lab0: {
                if (in_grouping_b_u(z, &G_V, 97, 252, 0) != 0) {
                    break 'lab0;
                }
                break 'l1;
            }
            z.c = (z.l - v_2);
            if !(eq_s_b(z, 2, &S_0) != 0) {
                return 0;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
    }
    return 1;
}

fn r_VX(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        v_1 = (z.l - z.c);
        {
            ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
            if (ret < 0) {
                return 0;
            }
            z.c = ret;
        }
        'l1: loop {
            v_2 = (z.l - z.c);
            'lab0: {
                if (in_grouping_b_u(z, &G_V, 97, 252, 0) != 0) {
                    break 'lab0;
                }
                break 'l1;
            }
            z.c = (z.l - v_2);
            if !(eq_s_b(z, 2, &S_1) != 0) {
                return 0;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
    }
    return 1;
}

fn r_C(z: &mut Z) -> i32 {
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        v_1 = (z.l - z.c);
        {
            v_2 = (z.l - z.c);
            'lab0: {
                if !(eq_s_b(z, 2, &S_2) != 0) {
                    break 'lab0;
                }
                return 0;
            }
            z.c = (z.l - v_2);
        }
        if (out_grouping_b_u(z, &G_V, 97, 252, 0) != 0) {
            return 0;
        }
        z.c = (z.l - v_1);
    }
    return 1;
}

fn r_lengthen_V(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut saved_c: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    {
        v_1 = (z.l - z.c);
        'lab0: {
            if (out_grouping_b_u(z, &G_V_WX, 97, 252, 0) != 0) {
                break 'lab0;
            }
            z.ket = z.c;
            among_var = find_among_b(z, &A_0, None);
            if !(among_var != 0) {
                break 'lab0;
            }
            z.bra = z.c;
            'l1: {
                match among_var {
                    1 => {
                        {
                            v_2 = (z.l - z.c);
                            'l2: loop {
                                v_3 = (z.l - z.c);
                                'lab1: {
                                    if (out_grouping_b_u(z, &G_AEIOU, 97, 252, 0) != 0) {
                                        break 'lab1;
                                    }
                                    break 'l2;
                                }
                                z.c = (z.l - v_3);
                                if (z.c > z.lb) {
                                    break 'lab0;
                                }
                                break 'l2;
                            }
                            z.c = (z.l - v_2);
                        }
                        {
                            ret = {
                                let mut t = std::mem::take(&mut z.x.s_ch);
                                let r = slice_to(z, &mut t);
                                z.x.s_ch = t;
                                r
                            };
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            saved_c = z.c;
                            ret = {
                                let (a, b, t) = (z.c, z.c, z.x.s_ch.clone());
                                insert_s(z, a, b, t.len() as i32, &t)
                            };
                            z.c = saved_c;
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    2 => {
                        {
                            v_4 = (z.l - z.c);
                            'l3: loop {
                                v_5 = (z.l - z.c);
                                'lab2: {
                                    if (out_grouping_b_u(z, &G_AEIOU, 97, 252, 0) != 0) {
                                        break 'lab2;
                                    }
                                    break 'l3;
                                }
                                z.c = (z.l - v_5);
                                if (z.c > z.lb) {
                                    break 'lab0;
                                }
                                break 'l3;
                            }
                            {
                                v_6 = (z.l - z.c);
                                'lab3: {
                                    'l4: loop {
                                        v_7 = (z.l - z.c);
                                        'lab4: {
                                            if (in_grouping_b_u(z, &G_AIOU, 97, 252, 0) != 0) {
                                                break 'lab4;
                                            }
                                            break 'l4;
                                        }
                                        z.c = (z.l - v_7);
                                        if (in_grouping_b_u(z, &G_E, 101, 235, 0) != 0) {
                                            break 'lab3;
                                        }
                                        if (z.c > z.lb) {
                                            break 'lab3;
                                        }
                                        break 'l4;
                                    }
                                    break 'lab0;
                                }
                                z.c = (z.l - v_6);
                            }
                            {
                                v_8 = (z.l - z.c);
                                'lab5: {
                                    {
                                        ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                                        if (ret < 0) {
                                            break 'lab5;
                                        }
                                        z.c = ret;
                                    }
                                    if (in_grouping_b_u(z, &G_AIOU, 97, 252, 0) != 0) {
                                        break 'lab5;
                                    }
                                    if (out_grouping_b_u(z, &G_AEIOU, 97, 252, 0) != 0) {
                                        break 'lab5;
                                    }
                                    break 'lab0;
                                }
                                z.c = (z.l - v_8);
                            }
                            z.c = (z.l - v_4);
                        }
                        {
                            ret = {
                                let mut t = std::mem::take(&mut z.x.s_ch);
                                let r = slice_to(z, &mut t);
                                z.x.s_ch = t;
                                r
                            };
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            saved_c = z.c;
                            ret = {
                                let (a, b, t) = (z.c, z.c, z.x.s_ch.clone());
                                insert_s(z, a, b, t.len() as i32, &t)
                            };
                            z.c = saved_c;
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    3 => {
                        {
                            ret = slice_from_s(z, 4, &S_3);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    4 => {
                        {
                            ret = slice_from_s(z, 3, &S_4);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l1;
                    }
                    _ => {}
                }
            }
        }
        z.c = (z.l - v_1);
    }
    return 1;
}

fn r_Step_1(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    z.ket = z.c;
    if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((540704 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_1, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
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
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 116)) {
                            break 'lab0;
                        }
                        z.c -= 1;
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        return 0;
                    }
                    z.c = (z.l - v_1);
                }
                {
                    ret = r_C(z);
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
            3 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 2, &S_5);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                'l2: loop {
                    v_2 = (z.l - z.c);
                    'lab1: {
                        {
                            v_3 = (z.l - z.c);
                            if !(eq_s_b(z, 2, &S_6) != 0) {
                                break 'lab1;
                            }
                            {
                                ret = r_R1(z);
                                if (ret == 0) {
                                    break 'lab1;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                ret = r_C(z);
                                if (ret == 0) {
                                    break 'lab1;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.c = (z.l - v_3);
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_lengthen_V(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_2);
                    'lab2: {
                        {
                            v_4 = (z.l - z.c);
                            if !(eq_s_b(z, 2, &S_7) != 0) {
                                break 'lab2;
                            }
                            {
                                ret = r_R1(z);
                                if (ret == 0) {
                                    break 'lab2;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            {
                                ret = r_C(z);
                                if (ret == 0) {
                                    break 'lab2;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.c = (z.l - v_4);
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_2);
                    {
                        ret = r_R1(z);
                        if (ret <= 0) {
                            return ret;
                        }
                    }
                    {
                        ret = r_C(z);
                        if (ret <= 0) {
                            return ret;
                        }
                    }
                    {
                        ret = slice_from_s(z, 1, &S_8);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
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
                    ret = slice_from_s(z, 2, &S_9);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = r_V(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 2, &S_10);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            7 => {
                'l3: loop {
                    v_5 = (z.l - z.c);
                    'lab3: {
                        if !(eq_s_b(z, 3, &S_11) != 0) {
                            break 'lab3;
                        }
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.bra = z.c;
                        {
                            ret = slice_from_s(z, 4, &S_12);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l3;
                    }
                    z.c = (z.l - v_5);
                    'lab4: {
                        if !(eq_s_b(z, 2, &S_13) != 0) {
                            break 'lab4;
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l3;
                    }
                    z.c = (z.l - v_5);
                    'lab5: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 100)) {
                            break 'lab5;
                        }
                        z.c -= 1;
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab5;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_C(z);
                            if (ret == 0) {
                                break 'lab5;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.bra = z.c;
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l3;
                    }
                    z.c = (z.l - v_5);
                    'lab6: {
                        'l4: loop {
                            v_6 = (z.l - z.c);
                            'lab7: {
                                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
                                    break 'lab7;
                                }
                                z.c -= 1;
                                break 'l4;
                            }
                            z.c = (z.l - v_6);
                            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 106)) {
                                break 'lab6;
                            }
                            z.c -= 1;
                            break 'l4;
                        }
                        {
                            ret = r_V(z);
                            if (ret == 0) {
                                break 'lab6;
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
                        break 'l3;
                    }
                    z.c = (z.l - v_5);
                    {
                        ret = r_R1(z);
                        if (ret <= 0) {
                            return ret;
                        }
                    }
                    {
                        ret = r_C(z);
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
                        ret = r_lengthen_V(z);
                        if (ret <= 0) {
                            return ret;
                        }
                    }
                    break 'l3;
                }
                break 'l1;
            }
            8 => {
                {
                    ret = slice_from_s(z, 2, &S_14);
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

fn r_Step_2(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
        return 0;
    }
    among_var = find_among_b(z, &A_2, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                'l2: loop {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if !(eq_s_b(z, 2, &S_15) != 0) {
                            break 'lab0;
                        }
                        z.bra = z.c;
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    'lab1: {
                        if !(eq_s_b(z, 2, &S_16) != 0) {
                            break 'lab1;
                        }
                        z.bra = z.c;
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab1;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_C(z);
                            if (ret == 0) {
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
                    z.c = (z.l - v_1);
                    'lab2: {
                        if !(eq_s_b(z, 3, &S_17) != 0) {
                            break 'lab2;
                        }
                        z.bra = z.c;
                        {
                            ret = slice_from_s(z, 2, &S_18);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    'lab3: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 116)) {
                            break 'lab3;
                        }
                        z.c -= 1;
                        z.bra = z.c;
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_VX(z);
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
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    'lab4: {
                        if !(eq_s_b(z, 3, &S_19) != 0) {
                            break 'lab4;
                        }
                        z.bra = z.c;
                        {
                            ret = slice_from_s(z, 3, &S_20);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    'lab5: {
                        if !(eq_s_b(z, 2, &S_21) != 0) {
                            break 'lab5;
                        }
                        z.bra = z.c;
                        {
                            ret = slice_from_s(z, 1, &S_22);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    'lab6: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 39)) {
                            break 'lab6;
                        }
                        z.c -= 1;
                        z.bra = z.c;
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab6;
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
                    z.c = (z.l - v_1);
                    z.bra = z.c;
                    {
                        ret = r_R1(z);
                        if (ret <= 0) {
                            return ret;
                        }
                    }
                    {
                        ret = r_C(z);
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
                    break 'l2;
                }
                break 'l1;
            }
            2 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 1, &S_23);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 4, &S_24);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 4, &S_25);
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
                    ret = r_C(z);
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
            6 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 1, &S_26);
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
                    ret = slice_from_s(z, 1, &S_27);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            8 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 1, &S_28);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            9 => {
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
                    ret = {
                        let (a, b) = (z.c, z.c);
                        insert_s(z, a, b, 1, &S_29)
                    };
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    ret = r_lengthen_V(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            10 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = r_C(z);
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
                    ret = {
                        let (a, b) = (z.c, z.c);
                        insert_s(z, a, b, 2, &S_30)
                    };
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    ret = r_lengthen_V(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            11 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = r_C(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 3, &S_31);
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

fn r_Step_3(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((1316016 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_3, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 3, &S_32);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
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
                    ret = r_lengthen_V(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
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
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 1, &S_33);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                'l2: loop {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if !(eq_s_b(z, 3, &S_34) != 0) {
                            break 'lab0;
                        }
                        {
                            ret = slice_from_s(z, 2, &S_35);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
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
                        ret = r_lengthen_V(z);
                        if (ret <= 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                break 'l1;
            }
            6 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = r_C(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 3, &S_36);
                    if (ret < 0) {
                        return ret;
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
                    ret = {
                        let (a, b) = (z.c, z.c);
                        insert_s(z, a, b, 1, &S_37)
                    };
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    ret = r_lengthen_V(z);
                    if (ret <= 0) {
                        return ret;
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
                    ret = {
                        let (a, b) = (z.c, z.c);
                        insert_s(z, a, b, 1, &S_38)
                    };
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    ret = r_lengthen_V(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            9 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = r_C(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 1, &S_39);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            10 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = r_C(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 1, &S_40);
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

fn r_Step_4(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    'l1: loop {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        'lab0: {
            if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                || !(((1315024 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                break 'lab0;
            }
            among_var = find_among_b(z, &A_4, None);
            if !(among_var != 0) {
                break 'lab0;
            }
            z.bra = z.c;
            'l2: {
                match among_var {
                    1 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_from_s(z, 2, &S_41);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_from_s(z, 3, &S_42);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    3 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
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
                    4 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_V(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_from_s(z, 1, &S_43);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    5 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_V(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_from_s(z, 1, &S_44);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    6 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_V(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_from_s(z, 1, &S_45);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    7 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_from_s(z, 4, &S_46);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    8 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = slice_from_s(z, 4, &S_47);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    9 => {
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            ret = r_C(z);
                            if (ret == 0) {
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
                        {
                            ret = r_lengthen_V(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    _ => {}
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        z.ket = z.c;
        if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((1310848 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            return 0;
        }
        if !(find_among_b(z, &A_5, None) != 0) {
            return 0;
        }
        z.bra = z.c;
        {
            ret = r_R1(z);
            if (ret <= 0) {
                return ret;
            }
        }
        {
            v_2 = (z.l - z.c);
            'lab1: {
                if !(eq_s_b(z, 3, &S_48) != 0) {
                    break 'lab1;
                }
                if (z.c > z.lb) {
                    break 'lab1;
                }
                return 0;
            }
            z.c = (z.l - v_2);
        }
        {
            ret = r_C(z);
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
            ret = r_lengthen_V(z);
            if (ret <= 0) {
                return ret;
            }
        }
        break 'l1;
    }
    return 1;
}

fn r_Step_7(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 116)) {
        return 0;
    }
    among_var = find_among_b(z, &A_6, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 1, &S_49);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 1, &S_50);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 1, &S_51);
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

fn r_Step_6(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((98532828 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_7, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 1, &S_52);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 1, &S_53);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 1, &S_54);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 1, &S_55);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = slice_from_s(z, 1, &S_56);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = slice_from_s(z, 1, &S_57);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            7 => {
                {
                    ret = slice_from_s(z, 1, &S_58);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            8 => {
                {
                    ret = slice_from_s(z, 1, &S_59);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            9 => {
                {
                    ret = slice_from_s(z, 1, &S_60);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            10 => {
                {
                    ret = slice_from_s(z, 1, &S_61);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            11 => {
                {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
                            break 'lab0;
                        }
                        z.c -= 1;
                        if (z.c > z.lb) {
                            break 'lab0;
                        }
                        return 0;
                    }
                    z.c = (z.l - v_1);
                }
                {
                    ret = slice_from_s(z, 1, &S_62);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            12 => {
                {
                    ret = slice_from_s(z, 1, &S_63);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            13 => {
                {
                    ret = slice_from_s(z, 1, &S_64);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            14 => {
                {
                    ret = slice_from_s(z, 1, &S_65);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            15 => {
                {
                    ret = slice_from_s(z, 1, &S_66);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            16 => {
                {
                    ret = slice_from_s(z, 1, &S_67);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            17 => {
                {
                    ret = slice_from_s(z, 1, &S_68);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            18 => {
                {
                    ret = slice_from_s(z, 1, &S_69);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            19 => {
                {
                    ret = slice_from_s(z, 1, &S_70);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            20 => {
                {
                    ret = slice_from_s(z, 1, &S_71);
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

fn r_Step_1c(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    z.ket = z.c;
    if ((z.c <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 100) && ((z.p[(z.c - 1) as usize] as i32) != 116)))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_8, None);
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
    {
        ret = r_C(z);
        if (ret <= 0) {
            return ret;
        }
    }
    'l1: {
        match among_var {
            1 => {
                {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 110)) {
                            break 'lab0;
                        }
                        z.c -= 1;
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        return 0;
                    }
                    z.c = (z.l - v_1);
                }
                'l2: loop {
                    v_2 = (z.l - z.c);
                    'lab1: {
                        if !(eq_s_b(z, 2, &S_72) != 0) {
                            break 'lab1;
                        }
                        if (z.c > z.lb) {
                            break 'lab1;
                        }
                        {
                            ret = slice_from_s(z, 1, &S_73);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_2);
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                break 'l1;
            }
            2 => {
                {
                    v_3 = (z.l - z.c);
                    'lab2: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 104)) {
                            break 'lab2;
                        }
                        z.c -= 1;
                        {
                            ret = r_R1(z);
                            if (ret == 0) {
                                break 'lab2;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        return 0;
                    }
                    z.c = (z.l - v_3);
                }
                {
                    v_4 = (z.l - z.c);
                    'lab3: {
                        if !(eq_s_b(z, 2, &S_74) != 0) {
                            break 'lab3;
                        }
                        if (z.c > z.lb) {
                            break 'lab3;
                        }
                        return 0;
                    }
                    z.c = (z.l - v_4);
                }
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
    return 1;
}

fn r_Lose_prefix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    z.bra = z.c;
    if !(eq_s(z, 2, &S_75) != 0) {
        return 0;
    }
    z.ket = z.c;
    {
        v_1 = z.c;
        {
            ret = skip_utf8(&z.p, z.c, z.l, 3);
            if (ret < 0) {
                return 0;
            }
            z.c = ret;
        }
        z.c = v_1;
    }
    {
        v_2 = z.c;
        'l1: loop {
            v_3 = z.c;
            'lab0: {
                'l2: loop {
                    v_4 = z.c;
                    'lab1: {
                        if !(eq_s(z, 2, &S_76) != 0) {
                            break 'lab1;
                        }
                        break 'l2;
                    }
                    z.c = v_4;
                    if (in_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                        break 'lab0;
                    }
                    break 'l2;
                }
                break 'l1;
            }
            z.c = v_3;
            {
                ret = skip_utf8(&z.p, z.c, z.l, 1);
                if (ret < 0) {
                    return 0;
                }
                z.c = ret;
            }
        }
        'l3: loop {
            v_5 = z.c;
            'lab2: {
                'l4: loop {
                    v_6 = z.c;
                    'lab3: {
                        if !(eq_s(z, 2, &S_77) != 0) {
                            break 'lab3;
                        }
                        break 'l4;
                    }
                    z.c = v_6;
                    if (in_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                        break 'lab2;
                    }
                    break 'l4;
                }
                continue 'l3;
            }
            z.c = v_5;
            break 'l3;
        }
        'lab4: {
            if (z.c < z.l) {
                break 'lab4;
            }
            return 0;
        }
        z.c = v_2;
    }
    if ((((z.c + 2) >= z.l) || (((z.p[(z.c + 2) as usize] as i32) >> 5) != 3))
        || !(((1314818 >> ((z.p[(z.c + 2) as usize] as i32) & 31)) & 1) != 0))
    {
        among_var = (-1);
    } else {
        among_var = find_among(z, &A_9, None);
    }
    'l5: {
        match among_var {
            1 => {
                return 0;
                break 'l5;
            }
            _ => {}
        }
    }
    z.x.b_GE_removed = 1;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    {
        v_7 = z.c;
        z.bra = z.c;
        'lab5: {
            if (((z.c + 1) >= z.l)
                || (((z.p[(z.c + 1) as usize] as i32) != 171)
                    && ((z.p[(z.c + 1) as usize] as i32) != 175)))
            {
                break 'lab5;
            }
            among_var = find_among(z, &A_10, None);
            if !(among_var != 0) {
                break 'lab5;
            }
            z.ket = z.c;
            'l6: {
                match among_var {
                    1 => {
                        {
                            ret = slice_from_s(z, 1, &S_78);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l6;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 1, &S_79);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l6;
                    }
                    _ => {}
                }
            }
        }
        z.c = v_7;
    }
    return 1;
}

fn r_Lose_infix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    {
        ret = skip_utf8(&z.p, z.c, z.l, 1);
        if (ret < 0) {
            return 0;
        }
        z.c = ret;
    }
    'l1: loop {
        z.bra = z.c;
        'lab0: {
            if !(eq_s(z, 2, &S_80) != 0) {
                break 'lab0;
            }
            z.ket = z.c;
            break 'l1;
        }
        {
            ret = skip_utf8(&z.p, z.c, z.l, 1);
            if (ret < 0) {
                return 0;
            }
            z.c = ret;
        }
    }
    {
        v_1 = z.c;
        {
            ret = skip_utf8(&z.p, z.c, z.l, 3);
            if (ret < 0) {
                return 0;
            }
            z.c = ret;
        }
        z.c = v_1;
    }
    {
        v_2 = z.c;
        'l2: loop {
            v_3 = z.c;
            'lab1: {
                'l3: loop {
                    v_4 = z.c;
                    'lab2: {
                        if !(eq_s(z, 2, &S_81) != 0) {
                            break 'lab2;
                        }
                        break 'l3;
                    }
                    z.c = v_4;
                    if (in_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                        break 'lab1;
                    }
                    break 'l3;
                }
                break 'l2;
            }
            z.c = v_3;
            {
                ret = skip_utf8(&z.p, z.c, z.l, 1);
                if (ret < 0) {
                    return 0;
                }
                z.c = ret;
            }
        }
        'l4: loop {
            v_5 = z.c;
            'lab3: {
                'l5: loop {
                    v_6 = z.c;
                    'lab4: {
                        if !(eq_s(z, 2, &S_82) != 0) {
                            break 'lab4;
                        }
                        break 'l5;
                    }
                    z.c = v_6;
                    if (in_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                        break 'lab3;
                    }
                    break 'l5;
                }
                continue 'l4;
            }
            z.c = v_5;
            break 'l4;
        }
        'lab5: {
            if (z.c < z.l) {
                break 'lab5;
            }
            return 0;
        }
        z.c = v_2;
    }
    z.x.b_GE_removed = 1;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    {
        v_7 = z.c;
        z.bra = z.c;
        'lab6: {
            if (((z.c + 1) >= z.l)
                || (((z.p[(z.c + 1) as usize] as i32) != 171)
                    && ((z.p[(z.c + 1) as usize] as i32) != 175)))
            {
                break 'lab6;
            }
            among_var = find_among(z, &A_11, None);
            if !(among_var != 0) {
                break 'lab6;
            }
            z.ket = z.c;
            'l6: {
                match among_var {
                    1 => {
                        {
                            ret = slice_from_s(z, 1, &S_83);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l6;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 1, &S_84);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l6;
                    }
                    _ => {}
                }
            }
        }
        z.c = v_7;
    }
    return 1;
}

fn r_measure(z: &mut Z) -> i32 {
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    z.x.i_p1 = z.l;
    z.x.i_p2 = z.l;
    {
        v_1 = z.c;
        'l1: loop {
            'lab1: {
                if (out_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                    break 'lab1;
                }
                continue 'l1;
            }
            break 'l1;
        }
        'lab0: {
            {
                v_2 = 1;
                'l2: loop {
                    v_3 = z.c;
                    'lab2: {
                        'l3: loop {
                            v_4 = z.c;
                            'lab3: {
                                if !(eq_s(z, 2, &S_85) != 0) {
                                    break 'lab3;
                                }
                                break 'l3;
                            }
                            z.c = v_4;
                            if (in_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                                break 'lab2;
                            }
                            break 'l3;
                        }
                        v_2 -= 1;
                        continue 'l2;
                    }
                    z.c = v_3;
                    break 'l2;
                }
                if (v_2 > 0) {
                    break 'lab0;
                }
            }
            if (out_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                break 'lab0;
            }
            z.x.i_p1 = z.c;
            'l4: loop {
                'lab4: {
                    if (out_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                        break 'lab4;
                    }
                    continue 'l4;
                }
                break 'l4;
            }
            {
                v_5 = 1;
                'l5: loop {
                    v_6 = z.c;
                    'lab5: {
                        'l6: loop {
                            v_7 = z.c;
                            'lab6: {
                                if !(eq_s(z, 2, &S_86) != 0) {
                                    break 'lab6;
                                }
                                break 'l6;
                            }
                            z.c = v_7;
                            if (in_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                                break 'lab5;
                            }
                            break 'l6;
                        }
                        v_5 -= 1;
                        continue 'l5;
                    }
                    z.c = v_6;
                    break 'l5;
                }
                if (v_5 > 0) {
                    break 'lab0;
                }
            }
            if (out_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                break 'lab0;
            }
            z.x.i_p2 = z.c;
        }
        z.c = v_1;
    }
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut b_stemmed: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_10: i32 = 0;
    let mut v_11: i32 = 0;
    let mut v_12: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    b_stemmed = 0;
    {
        ret = r_measure(z);
        if (ret <= 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_1 = (z.l - z.c);
        'lab0: {
            {
                ret = r_Step_1(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            b_stemmed = 1;
        }
        z.c = (z.l - v_1);
    }
    {
        v_2 = (z.l - z.c);
        'lab1: {
            {
                ret = r_Step_2(z);
                if (ret == 0) {
                    break 'lab1;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            b_stemmed = 1;
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        'lab2: {
            {
                ret = r_Step_3(z);
                if (ret == 0) {
                    break 'lab2;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            b_stemmed = 1;
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        'lab3: {
            {
                ret = r_Step_4(z);
                if (ret == 0) {
                    break 'lab3;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            b_stemmed = 1;
        }
        z.c = (z.l - v_4);
    }
    z.c = z.lb;
    z.x.b_GE_removed = 0;
    {
        v_5 = z.c;
        'lab4: {
            {
                v_6 = z.c;
                {
                    ret = r_Lose_prefix(z);
                    if (ret == 0) {
                        break 'lab4;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.c = v_6;
                {
                    ret = r_measure(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
            }
        }
        z.c = v_5;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_7 = (z.l - z.c);
        'lab5: {
            if !(z.x.b_GE_removed != 0) {
                break 'lab5;
            }
            b_stemmed = 1;
            {
                ret = r_Step_1c(z);
                if (ret == 0) {
                    break 'lab5;
                }
                if (ret < 0) {
                    return ret;
                }
            }
        }
        z.c = (z.l - v_7);
    }
    z.c = z.lb;
    z.x.b_GE_removed = 0;
    {
        v_8 = z.c;
        'lab6: {
            {
                v_9 = z.c;
                {
                    ret = r_Lose_infix(z);
                    if (ret == 0) {
                        break 'lab6;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.c = v_9;
                {
                    ret = r_measure(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
            }
        }
        z.c = v_8;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_10 = (z.l - z.c);
        'lab7: {
            if !(z.x.b_GE_removed != 0) {
                break 'lab7;
            }
            b_stemmed = 1;
            {
                ret = r_Step_1c(z);
                if (ret == 0) {
                    break 'lab7;
                }
                if (ret < 0) {
                    return ret;
                }
            }
        }
        z.c = (z.l - v_10);
    }
    z.c = z.lb;
    z.lb = z.c;
    z.c = z.l;
    {
        v_11 = (z.l - z.c);
        'lab8: {
            {
                ret = r_Step_7(z);
                if (ret == 0) {
                    break 'lab8;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            b_stemmed = 1;
        }
        z.c = (z.l - v_11);
    }
    {
        v_12 = (z.l - z.c);
        'lab9: {
            if !(b_stemmed != 0) {
                break 'lab9;
            }
            {
                ret = r_Step_6(z);
                if (ret == 0) {
                    break 'lab9;
                }
                if (ret < 0) {
                    return ret;
                }
            }
        }
        z.c = (z.l - v_12);
    }
    z.c = z.lb;
    return 1;
}
