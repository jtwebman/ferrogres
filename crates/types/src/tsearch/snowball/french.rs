//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_french.c`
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

static S_0: [u8; 2] = [113, 117];
static S_1: [u8; 1] = [85];
static S_2: [u8; 1] = [73];
static S_3: [u8; 1] = [89];
static S_4: [u8; 2] = [195, 171];
static S_5: [u8; 2] = [72, 101];
static S_6: [u8; 2] = [195, 175];
static S_7: [u8; 2] = [72, 105];
static S_8: [u8; 1] = [89];
static S_9: [u8; 1] = [85];
static S_10: [u8; 1] = [105];
static S_11: [u8; 1] = [117];
static S_12: [u8; 1] = [121];
static S_13: [u8; 2] = [195, 171];
static S_14: [u8; 2] = [195, 175];
static S_15: [u8; 2] = [105, 99];
static S_16: [u8; 3] = [105, 113, 85];
static S_17: [u8; 3] = [108, 111, 103];
static S_18: [u8; 1] = [117];
static S_19: [u8; 3] = [101, 110, 116];
static S_20: [u8; 2] = [97, 116];
static S_21: [u8; 3] = [101, 117, 120];
static S_22: [u8; 1] = [105];
static S_23: [u8; 3] = [97, 98, 108];
static S_24: [u8; 3] = [105, 113, 85];
static S_25: [u8; 2] = [97, 116];
static S_26: [u8; 2] = [105, 99];
static S_27: [u8; 3] = [105, 113, 85];
static S_28: [u8; 3] = [101, 97, 117];
static S_29: [u8; 2] = [97, 108];
static S_30: [u8; 2] = [111, 117];
static S_31: [u8; 3] = [101, 117, 120];
static S_32: [u8; 3] = [97, 110, 116];
static S_33: [u8; 3] = [101, 110, 116];
static S_34: [u8; 2] = [72, 105];
static S_35: [u8; 1] = [105];
static S_36: [u8; 2] = [195, 169];
static S_37: [u8; 2] = [195, 168];
static S_38: [u8; 1] = [101];
static S_39: [u8; 1] = [105];
static S_40: [u8; 2] = [195, 167];
static S_41: [u8; 1] = [99];
static S_0_0: [u8; 3] = [99, 111, 108];
static S_0_1: [u8; 2] = [110, 105];
static S_0_2: [u8; 3] = [112, 97, 114];
static S_0_3: [u8; 3] = [116, 97, 112];
static S_1_1: [u8; 1] = [72];
static S_1_2: [u8; 2] = [72, 101];
static S_1_3: [u8; 2] = [72, 105];
static S_1_4: [u8; 1] = [73];
static S_1_5: [u8; 1] = [85];
static S_1_6: [u8; 1] = [89];
static S_2_0: [u8; 3] = [105, 113, 85];
static S_2_1: [u8; 3] = [97, 98, 108];
static S_2_2: [u8; 4] = [73, 195, 168, 114];
static S_2_3: [u8; 4] = [105, 195, 168, 114];
static S_2_4: [u8; 3] = [101, 117, 115];
static S_2_5: [u8; 2] = [105, 118];
static S_3_0: [u8; 2] = [105, 99];
static S_3_1: [u8; 4] = [97, 98, 105, 108];
static S_3_2: [u8; 2] = [105, 118];
static S_4_0: [u8; 4] = [105, 113, 85, 101];
static S_4_1: [u8; 6] = [97, 116, 114, 105, 99, 101];
static S_4_2: [u8; 4] = [97, 110, 99, 101];
static S_4_3: [u8; 4] = [101, 110, 99, 101];
static S_4_4: [u8; 5] = [108, 111, 103, 105, 101];
static S_4_5: [u8; 4] = [97, 98, 108, 101];
static S_4_6: [u8; 4] = [105, 115, 109, 101];
static S_4_7: [u8; 4] = [101, 117, 115, 101];
static S_4_8: [u8; 4] = [105, 115, 116, 101];
static S_4_9: [u8; 3] = [105, 118, 101];
static S_4_10: [u8; 2] = [105, 102];
static S_4_11: [u8; 5] = [117, 115, 105, 111, 110];
static S_4_12: [u8; 5] = [97, 116, 105, 111, 110];
static S_4_13: [u8; 5] = [117, 116, 105, 111, 110];
static S_4_14: [u8; 5] = [97, 116, 101, 117, 114];
static S_4_15: [u8; 5] = [105, 113, 85, 101, 115];
static S_4_16: [u8; 7] = [97, 116, 114, 105, 99, 101, 115];
static S_4_17: [u8; 5] = [97, 110, 99, 101, 115];
static S_4_18: [u8; 5] = [101, 110, 99, 101, 115];
static S_4_19: [u8; 6] = [108, 111, 103, 105, 101, 115];
static S_4_20: [u8; 5] = [97, 98, 108, 101, 115];
static S_4_21: [u8; 5] = [105, 115, 109, 101, 115];
static S_4_22: [u8; 5] = [101, 117, 115, 101, 115];
static S_4_23: [u8; 5] = [105, 115, 116, 101, 115];
static S_4_24: [u8; 4] = [105, 118, 101, 115];
static S_4_25: [u8; 3] = [105, 102, 115];
static S_4_26: [u8; 6] = [117, 115, 105, 111, 110, 115];
static S_4_27: [u8; 6] = [97, 116, 105, 111, 110, 115];
static S_4_28: [u8; 6] = [117, 116, 105, 111, 110, 115];
static S_4_29: [u8; 6] = [97, 116, 101, 117, 114, 115];
static S_4_30: [u8; 5] = [109, 101, 110, 116, 115];
static S_4_31: [u8; 6] = [101, 109, 101, 110, 116, 115];
static S_4_32: [u8; 9] = [105, 115, 115, 101, 109, 101, 110, 116, 115];
static S_4_33: [u8; 5] = [105, 116, 195, 169, 115];
static S_4_34: [u8; 4] = [109, 101, 110, 116];
static S_4_35: [u8; 5] = [101, 109, 101, 110, 116];
static S_4_36: [u8; 8] = [105, 115, 115, 101, 109, 101, 110, 116];
static S_4_37: [u8; 6] = [97, 109, 109, 101, 110, 116];
static S_4_38: [u8; 6] = [101, 109, 109, 101, 110, 116];
static S_4_39: [u8; 3] = [97, 117, 120];
static S_4_40: [u8; 4] = [101, 97, 117, 120];
static S_4_41: [u8; 3] = [101, 117, 120];
static S_4_42: [u8; 3] = [111, 117, 120];
static S_4_43: [u8; 4] = [105, 116, 195, 169];
static S_5_0: [u8; 3] = [105, 114, 97];
static S_5_1: [u8; 2] = [105, 101];
static S_5_2: [u8; 4] = [105, 115, 115, 101];
static S_5_3: [u8; 7] = [105, 115, 115, 97, 110, 116, 101];
static S_5_4: [u8; 1] = [105];
static S_5_5: [u8; 4] = [105, 114, 97, 105];
static S_5_6: [u8; 2] = [105, 114];
static S_5_7: [u8; 4] = [105, 114, 97, 115];
static S_5_8: [u8; 3] = [105, 101, 115];
static S_5_9: [u8; 5] = [195, 174, 109, 101, 115];
static S_5_10: [u8; 5] = [105, 115, 115, 101, 115];
static S_5_11: [u8; 8] = [105, 115, 115, 97, 110, 116, 101, 115];
static S_5_12: [u8; 5] = [195, 174, 116, 101, 115];
static S_5_13: [u8; 2] = [105, 115];
static S_5_14: [u8; 5] = [105, 114, 97, 105, 115];
static S_5_15: [u8; 6] = [105, 115, 115, 97, 105, 115];
static S_5_16: [u8; 6] = [105, 114, 105, 111, 110, 115];
static S_5_17: [u8; 7] = [105, 115, 115, 105, 111, 110, 115];
static S_5_18: [u8; 5] = [105, 114, 111, 110, 115];
static S_5_19: [u8; 6] = [105, 115, 115, 111, 110, 115];
static S_5_20: [u8; 7] = [105, 115, 115, 97, 110, 116, 115];
static S_5_21: [u8; 2] = [105, 116];
static S_5_22: [u8; 5] = [105, 114, 97, 105, 116];
static S_5_23: [u8; 6] = [105, 115, 115, 97, 105, 116];
static S_5_24: [u8; 6] = [105, 115, 115, 97, 110, 116];
static S_5_25: [u8; 7] = [105, 114, 97, 73, 101, 110, 116];
static S_5_26: [u8; 8] = [105, 115, 115, 97, 73, 101, 110, 116];
static S_5_27: [u8; 5] = [105, 114, 101, 110, 116];
static S_5_28: [u8; 6] = [105, 115, 115, 101, 110, 116];
static S_5_29: [u8; 5] = [105, 114, 111, 110, 116];
static S_5_30: [u8; 3] = [195, 174, 116];
static S_5_31: [u8; 5] = [105, 114, 105, 101, 122];
static S_5_32: [u8; 6] = [105, 115, 115, 105, 101, 122];
static S_5_33: [u8; 4] = [105, 114, 101, 122];
static S_5_34: [u8; 5] = [105, 115, 115, 101, 122];
static S_6_0: [u8; 2] = [97, 108];
static S_6_1: [u8; 4] = [195, 169, 112, 108];
static S_6_2: [u8; 3] = [97, 117, 118];
static S_7_0: [u8; 1] = [97];
static S_7_1: [u8; 3] = [101, 114, 97];
static S_7_2: [u8; 4] = [97, 105, 115, 101];
static S_7_3: [u8; 4] = [97, 115, 115, 101];
static S_7_4: [u8; 4] = [97, 110, 116, 101];
static S_7_5: [u8; 3] = [195, 169, 101];
static S_7_6: [u8; 2] = [97, 105];
static S_7_7: [u8; 4] = [101, 114, 97, 105];
static S_7_8: [u8; 2] = [101, 114];
static S_7_9: [u8; 2] = [97, 115];
static S_7_10: [u8; 4] = [101, 114, 97, 115];
static S_7_11: [u8; 5] = [195, 162, 109, 101, 115];
static S_7_12: [u8; 5] = [97, 105, 115, 101, 115];
static S_7_13: [u8; 5] = [97, 115, 115, 101, 115];
static S_7_14: [u8; 5] = [97, 110, 116, 101, 115];
static S_7_15: [u8; 5] = [195, 162, 116, 101, 115];
static S_7_16: [u8; 4] = [195, 169, 101, 115];
static S_7_17: [u8; 3] = [97, 105, 115];
static S_7_18: [u8; 4] = [101, 97, 105, 115];
static S_7_19: [u8; 5] = [101, 114, 97, 105, 115];
static S_7_20: [u8; 4] = [105, 111, 110, 115];
static S_7_21: [u8; 6] = [101, 114, 105, 111, 110, 115];
static S_7_22: [u8; 7] = [97, 115, 115, 105, 111, 110, 115];
static S_7_23: [u8; 5] = [101, 114, 111, 110, 115];
static S_7_24: [u8; 4] = [97, 110, 116, 115];
static S_7_25: [u8; 3] = [195, 169, 115];
static S_7_26: [u8; 3] = [97, 105, 116];
static S_7_27: [u8; 5] = [101, 114, 97, 105, 116];
static S_7_28: [u8; 3] = [97, 110, 116];
static S_7_29: [u8; 5] = [97, 73, 101, 110, 116];
static S_7_30: [u8; 7] = [101, 114, 97, 73, 101, 110, 116];
static S_7_31: [u8; 6] = [195, 168, 114, 101, 110, 116];
static S_7_32: [u8; 6] = [97, 115, 115, 101, 110, 116];
static S_7_33: [u8; 5] = [101, 114, 111, 110, 116];
static S_7_34: [u8; 3] = [195, 162, 116];
static S_7_35: [u8; 2] = [101, 122];
static S_7_36: [u8; 3] = [105, 101, 122];
static S_7_37: [u8; 5] = [101, 114, 105, 101, 122];
static S_7_38: [u8; 6] = [97, 115, 115, 105, 101, 122];
static S_7_39: [u8; 4] = [101, 114, 101, 122];
static S_7_40: [u8; 2] = [195, 169];
static S_8_0: [u8; 1] = [101];
static S_8_1: [u8; 5] = [73, 195, 168, 114, 101];
static S_8_2: [u8; 5] = [105, 195, 168, 114, 101];
static S_8_3: [u8; 3] = [105, 111, 110];
static S_8_4: [u8; 3] = [73, 101, 114];
static S_8_5: [u8; 3] = [105, 101, 114];
static S_9_0: [u8; 3] = [101, 108, 108];
static S_9_1: [u8; 4] = [101, 105, 108, 108];
static S_9_2: [u8; 3] = [101, 110, 110];
static S_9_3: [u8; 3] = [111, 110, 110];
static S_9_4: [u8; 3] = [101, 116, 116];
static G_V: [u8; 20] = [
    17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 130, 103, 8, 5,
];
static G_OUX_ENDING: [u8; 2] = [65, 85];
static G_ELISION_CHAR: [u8; 3] = [131, 14, 3];
static G_KEEP_WITH_S: [u8; 17] = [1, 65, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128];
static A_0: [Among; 4] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_1: [Among; 7] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: -1,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_1_3,
        substring_i: -2,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_1_4,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_5,
        substring_i: -5,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_6,
        substring_i: -6,
        result: 3,
        function: 0,
    },
];
static A_2: [Among; 6] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: 3,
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
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_4,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_3: [Among; 3] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 2,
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
        result: 3,
        function: 0,
    },
];
static A_4: [Among; 44] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: 1,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_3,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_4_4,
        substring_i: 0,
        result: 3,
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
        result: 12,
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
        result: 8,
        function: 0,
    },
    Among {
        s: &S_4_10,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_4_11,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_12,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_13,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_14,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_16,
        substring_i: 0,
        result: 2,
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
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_4_19,
        substring_i: 0,
        result: 3,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_22,
        substring_i: 0,
        result: 12,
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
        result: 8,
        function: 0,
    },
    Among {
        s: &S_4_25,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_4_26,
        substring_i: 0,
        result: 4,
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
        result: 4,
        function: 0,
    },
    Among {
        s: &S_4_29,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_30,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_4_31,
        substring_i: -1,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_4_32,
        substring_i: -1,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_4_33,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_4_34,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_4_35,
        substring_i: -1,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_4_36,
        substring_i: -1,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_4_37,
        substring_i: -3,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_4_38,
        substring_i: -4,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_4_39,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_4_40,
        substring_i: -1,
        result: 9,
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
        result: 11,
        function: 0,
    },
    Among {
        s: &S_4_43,
        substring_i: 0,
        result: 7,
        function: 0,
    },
];
static A_5: [Among; 35] = [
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
        substring_i: -1,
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
        result: 1,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_14,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_15,
        substring_i: -2,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_22,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_23,
        substring_i: -2,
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
        result: 1,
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
        result: 1,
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
        result: 1,
        function: 0,
    },
];
static A_6: [Among; 3] = [
    Among {
        s: &S_6_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_6_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_7: [Among; 41] = [
    Among {
        s: &S_7_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_1,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_2,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_7_3,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_4,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_5,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_6,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_7,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_8,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_9,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_10,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_11,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_12,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_7_13,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_14,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_15,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_16,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_17,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_7_18,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_19,
        substring_i: -2,
        result: 2,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_22,
        substring_i: -2,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_23,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_24,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_25,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_26,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_27,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_28,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_29,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_30,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_31,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_32,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_33,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_34,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_35,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_36,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_37,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_38,
        substring_i: -2,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_39,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_40,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_8: [Among; 6] = [
    Among {
        s: &S_8_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_8_1,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_8_2,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_8_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_8_4,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_8_5,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_9: [Among; 5] = [
    Among {
        s: &S_9_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_9_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];

fn r_elisions(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.bra = z.c;
    'l1: loop {
        v_1 = z.c;
        'lab0: {
            if (in_grouping_u(z, &G_ELISION_CHAR, 99, 116, 0) != 0) {
                break 'lab0;
            }
            break 'l1;
        }
        z.c = v_1;
        if !(eq_s(z, 2, &S_0) != 0) {
            return 0;
        }
        break 'l1;
    }
    if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 39)) {
        return 0;
    }
    z.c += 1;
    z.ket = z.c;
    'lab1: {
        if (z.c < z.l) {
            break 'lab1;
        }
        return 0;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_prelude(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    'l1: loop {
        v_1 = z.c;
        'lab0: {
            'l2: loop {
                v_2 = z.c;
                'lab1: {
                    'l3: loop {
                        v_3 = z.c;
                        'lab2: {
                            if (in_grouping_u(z, &G_V, 97, 251, 0) != 0) {
                                break 'lab2;
                            }
                            z.bra = z.c;
                            'l4: loop {
                                v_4 = z.c;
                                'lab3: {
                                    if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 117)) {
                                        break 'lab3;
                                    }
                                    z.c += 1;
                                    z.ket = z.c;
                                    if (in_grouping_u(z, &G_V, 97, 251, 0) != 0) {
                                        break 'lab3;
                                    }
                                    {
                                        ret = slice_from_s(z, 1, &S_1);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l4;
                                }
                                z.c = v_4;
                                'lab4: {
                                    if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 105)) {
                                        break 'lab4;
                                    }
                                    z.c += 1;
                                    z.ket = z.c;
                                    if (in_grouping_u(z, &G_V, 97, 251, 0) != 0) {
                                        break 'lab4;
                                    }
                                    {
                                        ret = slice_from_s(z, 1, &S_2);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l4;
                                }
                                z.c = v_4;
                                if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                                    break 'lab2;
                                }
                                z.c += 1;
                                z.ket = z.c;
                                {
                                    ret = slice_from_s(z, 1, &S_3);
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                break 'l4;
                            }
                            break 'l3;
                        }
                        z.c = v_3;
                        z.bra = z.c;
                        'lab5: {
                            if !(eq_s(z, 2, &S_4) != 0) {
                                break 'lab5;
                            }
                            z.ket = z.c;
                            {
                                ret = slice_from_s(z, 2, &S_5);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l3;
                        }
                        z.c = v_3;
                        z.bra = z.c;
                        'lab6: {
                            if !(eq_s(z, 2, &S_6) != 0) {
                                break 'lab6;
                            }
                            z.ket = z.c;
                            {
                                ret = slice_from_s(z, 2, &S_7);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l3;
                        }
                        z.c = v_3;
                        z.bra = z.c;
                        'lab7: {
                            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                                break 'lab7;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            if (in_grouping_u(z, &G_V, 97, 251, 0) != 0) {
                                break 'lab7;
                            }
                            {
                                ret = slice_from_s(z, 1, &S_8);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l3;
                        }
                        z.c = v_3;
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 113)) {
                            break 'lab1;
                        }
                        z.c += 1;
                        z.bra = z.c;
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 117)) {
                            break 'lab1;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        {
                            ret = slice_from_s(z, 1, &S_9);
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
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    z.x.i_pV = z.l;
    z.x.i_p1 = z.l;
    z.x.i_p2 = z.l;
    {
        v_1 = z.c;
        'lab0: {
            'l1: loop {
                v_2 = z.c;
                'lab1: {
                    if (in_grouping_u(z, &G_V, 97, 251, 0) != 0) {
                        break 'lab1;
                    }
                    if (in_grouping_u(z, &G_V, 97, 251, 0) != 0) {
                        break 'lab1;
                    }
                    {
                        ret = skip_utf8(&z.p, z.c, z.l, 1);
                        if (ret < 0) {
                            break 'lab1;
                        }
                        z.c = ret;
                    }
                    break 'l1;
                }
                z.c = v_2;
                'lab2: {
                    if ((((z.c + 1) >= z.l) || (((z.p[(z.c + 1) as usize] as i32) >> 5) != 3))
                        || !(((33282 >> ((z.p[(z.c + 1) as usize] as i32) & 31)) & 1) != 0))
                    {
                        break 'lab2;
                    }
                    among_var = find_among(z, &A_0, None);
                    if !(among_var != 0) {
                        break 'lab2;
                    }
                    'l2: {
                        match among_var {
                            1 => {
                                if (in_grouping_u(z, &G_V, 97, 251, 0) != 0) {
                                    break 'lab2;
                                }
                                break 'l2;
                            }
                            _ => {}
                        }
                    }
                    break 'l1;
                }
                z.c = v_2;
                {
                    ret = skip_utf8(&z.p, z.c, z.l, 1);
                    if (ret < 0) {
                        break 'lab0;
                    }
                    z.c = ret;
                }
                {
                    ret = out_grouping_u(z, &G_V, 97, 251, 1);
                    if (ret < 0) {
                        break 'lab0;
                    }
                    z.c += ret;
                }
                break 'l1;
            }
            z.x.i_pV = z.c;
        }
        z.c = v_1;
    }
    {
        v_3 = z.c;
        'lab3: {
            {
                ret = out_grouping_u(z, &G_V, 97, 251, 1);
                if (ret < 0) {
                    break 'lab3;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 251, 1);
                if (ret < 0) {
                    break 'lab3;
                }
                z.c += ret;
            }
            z.x.i_p1 = z.c;
            {
                ret = out_grouping_u(z, &G_V, 97, 251, 1);
                if (ret < 0) {
                    break 'lab3;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 251, 1);
                if (ret < 0) {
                    break 'lab3;
                }
                z.c += ret;
            }
            z.x.i_p2 = z.c;
        }
        z.c = v_3;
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
        if (((z.c >= z.l) || (((z.p[(z.c + 0) as usize] as i32) >> 5) != 2))
            || !(((35652352 >> ((z.p[(z.c + 0) as usize] as i32) & 31)) & 1) != 0))
        {
            among_var = 7;
        } else {
            among_var = find_among(z, &A_1, None);
        }
        z.ket = z.c;
        'lab0: {
            'l2: {
                match among_var {
                    1 => {
                        {
                            ret = slice_from_s(z, 1, &S_10);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 1, &S_11);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    3 => {
                        {
                            ret = slice_from_s(z, 1, &S_12);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    4 => {
                        {
                            ret = slice_from_s(z, 2, &S_13);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    5 => {
                        {
                            ret = slice_from_s(z, 2, &S_14);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    6 => {
                        {
                            ret = slice_del(z);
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
    let mut v_10: i32 = 0;
    let mut v_11: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_4, None);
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
                        if !(eq_s_b(z, 2, &S_15) != 0) {
                            z.c = (z.l - v_1);
                            break 'lab0;
                        }
                        z.bra = z.c;
                        'l2: loop {
                            v_2 = (z.l - z.c);
                            'lab1: {
                                {
                                    ret = r_R2(z);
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
                            z.c = (z.l - v_2);
                            {
                                ret = slice_from_s(z, 3, &S_16);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l2;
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
                    ret = slice_from_s(z, 3, &S_17);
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
                    ret = slice_from_s(z, 1, &S_18);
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
                    ret = slice_from_s(z, 3, &S_19);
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
                {
                    v_3 = (z.l - z.c);
                    z.ket = z.c;
                    among_var = find_among_b(z, &A_2, None);
                    'lab2: {
                        if !(among_var != 0) {
                            z.c = (z.l - v_3);
                            break 'lab2;
                        }
                        z.bra = z.c;
                        'l3: {
                            match among_var {
                                1 => {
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
                                    z.ket = z.c;
                                    if !(eq_s_b(z, 2, &S_20) != 0) {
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
                                    break 'l3;
                                }
                                2 => {
                                    'l4: loop {
                                        v_4 = (z.l - z.c);
                                        'lab3: {
                                            {
                                                ret = r_R2(z);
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
                                            break 'l4;
                                        }
                                        z.c = (z.l - v_4);
                                        {
                                            ret = r_R1(z);
                                            if (ret == 0) {
                                                z.c = (z.l - v_3);
                                                break 'lab2;
                                            }
                                            if (ret < 0) {
                                                return ret;
                                            }
                                        }
                                        {
                                            ret = slice_from_s(z, 3, &S_21);
                                            if (ret < 0) {
                                                return ret;
                                            }
                                        }
                                        break 'l4;
                                    }
                                    break 'l3;
                                }
                                3 => {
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
                                    break 'l3;
                                }
                                4 => {
                                    {
                                        ret = r_RV(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_3);
                                            break 'lab2;
                                        }
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    {
                                        ret = slice_from_s(z, 1, &S_22);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                _ => {}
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
                    v_5 = (z.l - z.c);
                    z.ket = z.c;
                    'lab4: {
                        if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                            || !(((4198408 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                        {
                            z.c = (z.l - v_5);
                            break 'lab4;
                        }
                        among_var = find_among_b(z, &A_3, None);
                        if !(among_var != 0) {
                            z.c = (z.l - v_5);
                            break 'lab4;
                        }
                        z.bra = z.c;
                        'l5: {
                            match among_var {
                                1 => {
                                    'l6: loop {
                                        v_6 = (z.l - z.c);
                                        'lab5: {
                                            {
                                                ret = r_R2(z);
                                                if (ret == 0) {
                                                    break 'lab5;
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
                                            break 'l6;
                                        }
                                        z.c = (z.l - v_6);
                                        {
                                            ret = slice_from_s(z, 3, &S_23);
                                            if (ret < 0) {
                                                return ret;
                                            }
                                        }
                                        break 'l6;
                                    }
                                    break 'l5;
                                }
                                2 => {
                                    'l7: loop {
                                        v_7 = (z.l - z.c);
                                        'lab6: {
                                            {
                                                ret = r_R2(z);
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
                                            break 'l7;
                                        }
                                        z.c = (z.l - v_7);
                                        {
                                            ret = slice_from_s(z, 3, &S_24);
                                            if (ret < 0) {
                                                return ret;
                                            }
                                        }
                                        break 'l7;
                                    }
                                    break 'l5;
                                }
                                3 => {
                                    {
                                        ret = r_R2(z);
                                        if (ret == 0) {
                                            z.c = (z.l - v_5);
                                            break 'lab4;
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
                                    break 'l5;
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
                    v_8 = (z.l - z.c);
                    z.ket = z.c;
                    'lab7: {
                        if !(eq_s_b(z, 2, &S_25) != 0) {
                            z.c = (z.l - v_8);
                            break 'lab7;
                        }
                        z.bra = z.c;
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                z.c = (z.l - v_8);
                                break 'lab7;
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
                        if !(eq_s_b(z, 2, &S_26) != 0) {
                            z.c = (z.l - v_8);
                            break 'lab7;
                        }
                        z.bra = z.c;
                        'l8: loop {
                            v_9 = (z.l - z.c);
                            'lab8: {
                                {
                                    ret = r_R2(z);
                                    if (ret == 0) {
                                        break 'lab8;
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
                                break 'l8;
                            }
                            z.c = (z.l - v_9);
                            {
                                ret = slice_from_s(z, 3, &S_27);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l8;
                        }
                    }
                }
                break 'l1;
            }
            9 => {
                {
                    ret = slice_from_s(z, 3, &S_28);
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
                    ret = slice_from_s(z, 2, &S_29);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            11 => {
                if (in_grouping_b_u(z, &G_OUX_ENDING, 98, 112, 0) != 0) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 2, &S_30);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            12 => {
                'l9: loop {
                    v_10 = (z.l - z.c);
                    'lab9: {
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                break 'lab9;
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
                        break 'l9;
                    }
                    z.c = (z.l - v_10);
                    {
                        ret = r_R1(z);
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
                    break 'l9;
                }
                break 'l1;
            }
            13 => {
                {
                    ret = r_R1(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                if (out_grouping_b_u(z, &G_V, 97, 251, 0) != 0) {
                    return 0;
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            14 => {
                {
                    ret = r_RV(z);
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
                return 0;
                break 'l1;
            }
            15 => {
                {
                    ret = r_RV(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                {
                    ret = slice_from_s(z, 3, &S_33);
                    if (ret < 0) {
                        return ret;
                    }
                }
                return 0;
                break 'l1;
            }
            16 => {
                {
                    v_11 = (z.l - z.c);
                    if (in_grouping_b_u(z, &G_V, 97, 251, 0) != 0) {
                        return 0;
                    }
                    {
                        ret = r_RV(z);
                        if (ret <= 0) {
                            return ret;
                        }
                    }
                    z.c = (z.l - v_11);
                }
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                return 0;
                break 'l1;
            }
            _ => {}
        }
    }
    return 1;
}

fn r_i_verb_suffix(z: &mut Z) -> i32 {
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
        if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((68944418 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            z.lb = v_1;
            return 0;
        }
        if !(find_among_b(z, &A_5, None) != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        {
            v_2 = (z.l - z.c);
            'lab0: {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 72)) {
                    break 'lab0;
                }
                z.c -= 1;
                {
                    z.lb = v_1;
                    return 0;
                }
            }
            z.c = (z.l - v_2);
        }
        if (out_grouping_b_u(z, &G_V, 97, 251, 0) != 0) {
            z.lb = v_1;
            return 0;
        }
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

fn r_verb_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    {
        if (z.c < z.x.i_pV) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_pV;
        z.ket = z.c;
        among_var = find_among_b(z, &A_7, None);
        if !(among_var != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_1;
    }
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
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    v_2 = (z.l - z.c);
                    'lab0: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
                            z.c = (z.l - v_2);
                            break 'lab0;
                        }
                        z.c -= 1;
                        {
                            ret = r_RV(z);
                            if (ret == 0) {
                                z.c = (z.l - v_2);
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.bra = z.c;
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
                    v_3 = (z.l - z.c);
                    'lab1: {
                        if (((z.c - 1) <= z.lb)
                            || (((z.p[(z.c - 1) as usize] as i32) != 108)
                                && ((z.p[(z.c - 1) as usize] as i32) != 118)))
                        {
                            break 'lab1;
                        }
                        among_var = find_among_b(z, &A_6, None);
                        if !(among_var != 0) {
                            break 'lab1;
                        }
                        'l2: {
                            match among_var {
                                1 => {
                                    {
                                        ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                                        if (ret < 0) {
                                            break 'lab1;
                                        }
                                        z.c = ret;
                                    }
                                    if (z.c > z.lb) {
                                        break 'lab1;
                                    }
                                    break 'l2;
                                }
                                _ => {}
                            }
                        }
                        return 0;
                    }
                    z.c = (z.l - v_3);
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

fn r_residual_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        'lab0: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 115)) {
                z.c = (z.l - v_1);
                break 'lab0;
            }
            z.c -= 1;
            z.bra = z.c;
            {
                v_2 = (z.l - z.c);
                'l1: loop {
                    v_3 = (z.l - z.c);
                    'lab1: {
                        if !(eq_s_b(z, 2, &S_34) != 0) {
                            break 'lab1;
                        }
                        break 'l1;
                    }
                    z.c = (z.l - v_3);
                    if (out_grouping_b_u(z, &G_KEEP_WITH_S, 97, 232, 0) != 0) {
                        z.c = (z.l - v_1);
                        break 'lab0;
                    }
                    break 'l1;
                }
                z.c = (z.l - v_2);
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
        if (z.c < z.x.i_pV) {
            return 0;
        }
        v_4 = z.lb;
        z.lb = z.x.i_pV;
        z.ket = z.c;
        if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((278560 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            z.lb = v_4;
            return 0;
        }
        among_var = find_among_b(z, &A_8, None);
        if !(among_var != 0) {
            z.lb = v_4;
            return 0;
        }
        z.bra = z.c;
        'l2: {
            match among_var {
                1 => {
                    {
                        ret = r_R2(z);
                        if (ret == 0) {
                            z.lb = v_4;
                            return 0;
                        }
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    'l3: loop {
                        v_5 = (z.l - z.c);
                        'lab2: {
                            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 115)) {
                                break 'lab2;
                            }
                            z.c -= 1;
                            break 'l3;
                        }
                        z.c = (z.l - v_5);
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 116)) {
                            z.lb = v_4;
                            return 0;
                        }
                        z.c -= 1;
                        break 'l3;
                    }
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                2 => {
                    {
                        ret = slice_from_s(z, 1, &S_35);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                3 => {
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
        z.lb = v_4;
    }
    return 1;
}

fn r_un_double(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        v_1 = (z.l - z.c);
        if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((1069056 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            return 0;
        }
        if !(find_among_b(z, &A_9, None) != 0) {
            return 0;
        }
        z.c = (z.l - v_1);
    }
    z.ket = z.c;
    {
        ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
        if (ret < 0) {
            return 0;
        }
        z.c = ret;
    }
    z.bra = z.c;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_un_accent(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        v_1 = 1;
        'l1: loop {
            'lab0: {
                if (out_grouping_b_u(z, &G_V, 97, 251, 0) != 0) {
                    break 'lab0;
                }
                v_1 -= 1;
                continue 'l1;
            }
            break 'l1;
        }
        if (v_1 > 0) {
            return 0;
        }
    }
    z.ket = z.c;
    'l2: loop {
        v_2 = (z.l - z.c);
        'lab1: {
            if !(eq_s_b(z, 2, &S_36) != 0) {
                break 'lab1;
            }
            break 'l2;
        }
        z.c = (z.l - v_2);
        if !(eq_s_b(z, 2, &S_37) != 0) {
            return 0;
        }
        break 'l2;
    }
    z.bra = z.c;
    {
        ret = slice_from_s(z, 1, &S_38);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_10: i32 = 0;
    let mut v_11: i32 = 0;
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
            ret = r_elisions(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    {
        v_2 = z.c;
        {
            ret = r_prelude(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_2;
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
        v_3 = (z.l - z.c);
        'lab0: {
            'l1: loop {
                v_4 = (z.l - z.c);
                'lab1: {
                    {
                        v_5 = (z.l - z.c);
                        'l2: loop {
                            v_6 = (z.l - z.c);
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
                            z.c = (z.l - v_6);
                            'lab3: {
                                {
                                    ret = r_i_verb_suffix(z);
                                    if (ret == 0) {
                                        break 'lab3;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                break 'l2;
                            }
                            z.c = (z.l - v_6);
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
                        z.c = (z.l - v_5);
                        {
                            v_7 = (z.l - z.c);
                            z.ket = z.c;
                            'lab4: {
                                'l3: loop {
                                    v_8 = (z.l - z.c);
                                    'lab5: {
                                        if ((z.c <= z.lb)
                                            || ((z.p[(z.c - 1) as usize] as i32) != 89))
                                        {
                                            break 'lab5;
                                        }
                                        z.c -= 1;
                                        z.bra = z.c;
                                        {
                                            ret = slice_from_s(z, 1, &S_39);
                                            if (ret < 0) {
                                                return ret;
                                            }
                                        }
                                        break 'l3;
                                    }
                                    z.c = (z.l - v_8);
                                    if !(eq_s_b(z, 2, &S_40) != 0) {
                                        z.c = (z.l - v_7);
                                        break 'lab4;
                                    }
                                    z.bra = z.c;
                                    {
                                        ret = slice_from_s(z, 1, &S_41);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                            }
                        }
                    }
                    break 'l1;
                }
                z.c = (z.l - v_4);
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
        z.c = (z.l - v_3);
    }
    {
        v_9 = (z.l - z.c);
        {
            ret = r_un_double(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_9);
    }
    {
        v_10 = (z.l - z.c);
        {
            ret = r_un_accent(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_10);
    }
    z.c = z.lb;
    {
        v_11 = z.c;
        {
            ret = r_postlude(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_11;
    }
    return 1;
}
