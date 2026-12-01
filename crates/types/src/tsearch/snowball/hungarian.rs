//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_hungarian.c`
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
    pub i_p1: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 1] = [97];
static S_1: [u8; 1] = [101];
static S_2: [u8; 1] = [101];
static S_3: [u8; 1] = [97];
static S_4: [u8; 1] = [97];
static S_5: [u8; 1] = [101];
static S_6: [u8; 1] = [97];
static S_7: [u8; 1] = [101];
static S_8: [u8; 1] = [101];
static S_9: [u8; 1] = [97];
static S_10: [u8; 1] = [97];
static S_11: [u8; 1] = [101];
static S_12: [u8; 1] = [97];
static S_13: [u8; 1] = [101];
static S_0_0: [u8; 2] = [195, 161];
static S_0_1: [u8; 2] = [195, 169];
static S_1_0: [u8; 2] = [98, 98];
static S_1_1: [u8; 2] = [99, 99];
static S_1_2: [u8; 2] = [100, 100];
static S_1_3: [u8; 2] = [102, 102];
static S_1_4: [u8; 2] = [103, 103];
static S_1_5: [u8; 2] = [106, 106];
static S_1_6: [u8; 2] = [107, 107];
static S_1_7: [u8; 2] = [108, 108];
static S_1_8: [u8; 2] = [109, 109];
static S_1_9: [u8; 2] = [110, 110];
static S_1_10: [u8; 2] = [112, 112];
static S_1_11: [u8; 2] = [114, 114];
static S_1_12: [u8; 3] = [99, 99, 115];
static S_1_13: [u8; 2] = [115, 115];
static S_1_14: [u8; 3] = [122, 122, 115];
static S_1_15: [u8; 2] = [116, 116];
static S_1_16: [u8; 2] = [118, 118];
static S_1_17: [u8; 3] = [103, 103, 121];
static S_1_18: [u8; 3] = [108, 108, 121];
static S_1_19: [u8; 3] = [110, 110, 121];
static S_1_20: [u8; 3] = [116, 116, 121];
static S_1_21: [u8; 3] = [115, 115, 122];
static S_1_22: [u8; 2] = [122, 122];
static S_2_0: [u8; 2] = [97, 108];
static S_2_1: [u8; 2] = [101, 108];
static S_3_0: [u8; 2] = [98, 97];
static S_3_1: [u8; 2] = [114, 97];
static S_3_2: [u8; 2] = [98, 101];
static S_3_3: [u8; 2] = [114, 101];
static S_3_4: [u8; 2] = [105, 103];
static S_3_5: [u8; 3] = [110, 97, 107];
static S_3_6: [u8; 3] = [110, 101, 107];
static S_3_7: [u8; 3] = [118, 97, 108];
static S_3_8: [u8; 3] = [118, 101, 108];
static S_3_9: [u8; 2] = [117, 108];
static S_3_10: [u8; 4] = [98, 197, 145, 108];
static S_3_11: [u8; 4] = [114, 197, 145, 108];
static S_3_12: [u8; 4] = [116, 197, 145, 108];
static S_3_13: [u8; 4] = [110, 195, 161, 108];
static S_3_14: [u8; 4] = [110, 195, 169, 108];
static S_3_15: [u8; 4] = [98, 195, 179, 108];
static S_3_16: [u8; 4] = [114, 195, 179, 108];
static S_3_17: [u8; 4] = [116, 195, 179, 108];
static S_3_18: [u8; 3] = [195, 188, 108];
static S_3_19: [u8; 1] = [110];
static S_3_20: [u8; 2] = [97, 110];
static S_3_21: [u8; 3] = [98, 97, 110];
static S_3_22: [u8; 2] = [101, 110];
static S_3_23: [u8; 3] = [98, 101, 110];
static S_3_24: [u8; 7] = [107, 195, 169, 112, 112, 101, 110];
static S_3_25: [u8; 2] = [111, 110];
static S_3_26: [u8; 3] = [195, 182, 110];
static S_3_27: [u8; 5] = [107, 195, 169, 112, 112];
static S_3_28: [u8; 3] = [107, 111, 114];
static S_3_29: [u8; 1] = [116];
static S_3_30: [u8; 2] = [97, 116];
static S_3_31: [u8; 2] = [101, 116];
static S_3_32: [u8; 5] = [107, 195, 169, 110, 116];
static S_3_33: [u8; 7] = [97, 110, 107, 195, 169, 110, 116];
static S_3_34: [u8; 7] = [101, 110, 107, 195, 169, 110, 116];
static S_3_35: [u8; 7] = [111, 110, 107, 195, 169, 110, 116];
static S_3_36: [u8; 2] = [111, 116];
static S_3_37: [u8; 4] = [195, 169, 114, 116];
static S_3_38: [u8; 3] = [195, 182, 116];
static S_3_39: [u8; 3] = [104, 101, 122];
static S_3_40: [u8; 3] = [104, 111, 122];
static S_3_41: [u8; 4] = [104, 195, 182, 122];
static S_3_42: [u8; 3] = [118, 195, 161];
static S_3_43: [u8; 3] = [118, 195, 169];
static S_4_0: [u8; 3] = [195, 161, 110];
static S_4_1: [u8; 3] = [195, 169, 110];
static S_4_2: [u8; 8] = [195, 161, 110, 107, 195, 169, 110, 116];
static S_5_0: [u8; 4] = [115, 116, 117, 108];
static S_5_1: [u8; 5] = [97, 115, 116, 117, 108];
static S_5_2: [u8; 6] = [195, 161, 115, 116, 117, 108];
static S_5_3: [u8; 5] = [115, 116, 195, 188, 108];
static S_5_4: [u8; 6] = [101, 115, 116, 195, 188, 108];
static S_5_5: [u8; 7] = [195, 169, 115, 116, 195, 188, 108];
static S_6_0: [u8; 2] = [195, 161];
static S_6_1: [u8; 2] = [195, 169];
static S_7_0: [u8; 1] = [107];
static S_7_1: [u8; 2] = [97, 107];
static S_7_2: [u8; 2] = [101, 107];
static S_7_3: [u8; 2] = [111, 107];
static S_7_4: [u8; 3] = [195, 161, 107];
static S_7_5: [u8; 3] = [195, 169, 107];
static S_7_6: [u8; 3] = [195, 182, 107];
static S_8_0: [u8; 3] = [195, 169, 105];
static S_8_1: [u8; 5] = [195, 161, 195, 169, 105];
static S_8_2: [u8; 5] = [195, 169, 195, 169, 105];
static S_8_3: [u8; 2] = [195, 169];
static S_8_4: [u8; 3] = [107, 195, 169];
static S_8_5: [u8; 4] = [97, 107, 195, 169];
static S_8_6: [u8; 4] = [101, 107, 195, 169];
static S_8_7: [u8; 4] = [111, 107, 195, 169];
static S_8_8: [u8; 5] = [195, 161, 107, 195, 169];
static S_8_9: [u8; 5] = [195, 169, 107, 195, 169];
static S_8_10: [u8; 5] = [195, 182, 107, 195, 169];
static S_8_11: [u8; 4] = [195, 169, 195, 169];
static S_9_0: [u8; 1] = [97];
static S_9_1: [u8; 2] = [106, 97];
static S_9_2: [u8; 1] = [100];
static S_9_3: [u8; 2] = [97, 100];
static S_9_4: [u8; 2] = [101, 100];
static S_9_5: [u8; 2] = [111, 100];
static S_9_6: [u8; 3] = [195, 161, 100];
static S_9_7: [u8; 3] = [195, 169, 100];
static S_9_8: [u8; 3] = [195, 182, 100];
static S_9_9: [u8; 1] = [101];
static S_9_10: [u8; 2] = [106, 101];
static S_9_11: [u8; 2] = [110, 107];
static S_9_12: [u8; 3] = [117, 110, 107];
static S_9_13: [u8; 4] = [195, 161, 110, 107];
static S_9_14: [u8; 4] = [195, 169, 110, 107];
static S_9_15: [u8; 4] = [195, 188, 110, 107];
static S_9_16: [u8; 2] = [117, 107];
static S_9_17: [u8; 3] = [106, 117, 107];
static S_9_18: [u8; 5] = [195, 161, 106, 117, 107];
static S_9_19: [u8; 3] = [195, 188, 107];
static S_9_20: [u8; 4] = [106, 195, 188, 107];
static S_9_21: [u8; 6] = [195, 169, 106, 195, 188, 107];
static S_9_22: [u8; 1] = [109];
static S_9_23: [u8; 2] = [97, 109];
static S_9_24: [u8; 2] = [101, 109];
static S_9_25: [u8; 2] = [111, 109];
static S_9_26: [u8; 3] = [195, 161, 109];
static S_9_27: [u8; 3] = [195, 169, 109];
static S_9_28: [u8; 1] = [111];
static S_9_29: [u8; 2] = [195, 161];
static S_9_30: [u8; 2] = [195, 169];
static S_10_0: [u8; 2] = [105, 100];
static S_10_1: [u8; 3] = [97, 105, 100];
static S_10_2: [u8; 4] = [106, 97, 105, 100];
static S_10_3: [u8; 3] = [101, 105, 100];
static S_10_4: [u8; 4] = [106, 101, 105, 100];
static S_10_5: [u8; 4] = [195, 161, 105, 100];
static S_10_6: [u8; 4] = [195, 169, 105, 100];
static S_10_7: [u8; 1] = [105];
static S_10_8: [u8; 2] = [97, 105];
static S_10_9: [u8; 3] = [106, 97, 105];
static S_10_10: [u8; 2] = [101, 105];
static S_10_11: [u8; 3] = [106, 101, 105];
static S_10_12: [u8; 3] = [195, 161, 105];
static S_10_13: [u8; 3] = [195, 169, 105];
static S_10_14: [u8; 4] = [105, 116, 101, 107];
static S_10_15: [u8; 5] = [101, 105, 116, 101, 107];
static S_10_16: [u8; 6] = [106, 101, 105, 116, 101, 107];
static S_10_17: [u8; 6] = [195, 169, 105, 116, 101, 107];
static S_10_18: [u8; 2] = [105, 107];
static S_10_19: [u8; 3] = [97, 105, 107];
static S_10_20: [u8; 4] = [106, 97, 105, 107];
static S_10_21: [u8; 3] = [101, 105, 107];
static S_10_22: [u8; 4] = [106, 101, 105, 107];
static S_10_23: [u8; 4] = [195, 161, 105, 107];
static S_10_24: [u8; 4] = [195, 169, 105, 107];
static S_10_25: [u8; 3] = [105, 110, 107];
static S_10_26: [u8; 4] = [97, 105, 110, 107];
static S_10_27: [u8; 5] = [106, 97, 105, 110, 107];
static S_10_28: [u8; 4] = [101, 105, 110, 107];
static S_10_29: [u8; 5] = [106, 101, 105, 110, 107];
static S_10_30: [u8; 5] = [195, 161, 105, 110, 107];
static S_10_31: [u8; 5] = [195, 169, 105, 110, 107];
static S_10_32: [u8; 5] = [97, 105, 116, 111, 107];
static S_10_33: [u8; 6] = [106, 97, 105, 116, 111, 107];
static S_10_34: [u8; 6] = [195, 161, 105, 116, 111, 107];
static S_10_35: [u8; 2] = [105, 109];
static S_10_36: [u8; 3] = [97, 105, 109];
static S_10_37: [u8; 4] = [106, 97, 105, 109];
static S_10_38: [u8; 3] = [101, 105, 109];
static S_10_39: [u8; 4] = [106, 101, 105, 109];
static S_10_40: [u8; 4] = [195, 161, 105, 109];
static S_10_41: [u8; 4] = [195, 169, 105, 109];
static G_V: [u8; 35] = [
    17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 17, 36, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 0, 0, 0, 1,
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
static A_1: [Among; 23] = [
    Among {
        s: &S_1_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_10,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_11,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_12,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_13,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_14,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_15,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_16,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_17,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_18,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_19,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_20,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_21,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_22,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_2: [Among; 2] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_3: [Among; 44] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_10,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_11,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_12,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_13,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_14,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_15,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_16,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_17,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_18,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_19,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_20,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_21,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_22,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_23,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_24,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_25,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_26,
        substring_i: -7,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_27,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_28,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_29,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_30,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_31,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_32,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_33,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_34,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_35,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_36,
        substring_i: -7,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_37,
        substring_i: -8,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_38,
        substring_i: -9,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_39,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_40,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_41,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_42,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_3_43,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_4: [Among; 3] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: 2,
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
        result: 2,
        function: 0,
    },
];
static A_5: [Among; 6] = [
    Among {
        s: &S_5_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_2,
        substring_i: -2,
        result: 2,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_5,
        substring_i: -2,
        result: 3,
        function: 0,
    },
];
static A_6: [Among; 2] = [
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
];
static A_7: [Among; 7] = [
    Among {
        s: &S_7_0,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_1,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_2,
        substring_i: -2,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_3,
        substring_i: -3,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_7_4,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_5,
        substring_i: -5,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_7_6,
        substring_i: -6,
        result: 3,
        function: 0,
    },
];
static A_8: [Among; 12] = [
    Among {
        s: &S_8_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_8_1,
        substring_i: -1,
        result: 3,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_8_5,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_8_6,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_8_7,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_8_8,
        substring_i: -4,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_8_9,
        substring_i: -5,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_8_10,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_8_11,
        substring_i: -8,
        result: 2,
        function: 0,
    },
];
static A_9: [Among; 31] = [
    Among {
        s: &S_9_0,
        substring_i: 0,
        result: 1,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_3,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_4,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_5,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_6,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_9_7,
        substring_i: -5,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_9_8,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_10,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_12,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_13,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_9_14,
        substring_i: -3,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_9_15,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_17,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_18,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_9_19,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_20,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_21,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_9_22,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_23,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_24,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_25,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_26,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_9_27,
        substring_i: -5,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_9_28,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_29,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_9_30,
        substring_i: 0,
        result: 3,
        function: 0,
    },
];
static A_10: [Among; 42] = [
    Among {
        s: &S_10_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_2,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_3,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_4,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_5,
        substring_i: -5,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_6,
        substring_i: -6,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_8,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_9,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_10,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_11,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_12,
        substring_i: -5,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_13,
        substring_i: -6,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_15,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_16,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_17,
        substring_i: -3,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_19,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_20,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_21,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_22,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_23,
        substring_i: -5,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_24,
        substring_i: -6,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_26,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_27,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_28,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_29,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_30,
        substring_i: -5,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_31,
        substring_i: -6,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_32,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_33,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_34,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_35,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_36,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_37,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_38,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_39,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_40,
        substring_i: -5,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_41,
        substring_i: -6,
        result: 3,
        function: 0,
    },
];

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    z.x.i_p1 = z.l;
    'l1: loop {
        v_1 = z.c;
        'lab0: {
            if (in_grouping_u(z, &G_V, 97, 369, 0) != 0) {
                break 'lab0;
            }
            {
                v_2 = z.c;
                'lab1: {
                    {
                        ret = in_grouping_u(z, &G_V, 97, 369, 1);
                        if (ret < 0) {
                            break 'lab1;
                        }
                        z.c += ret;
                    }
                    z.x.i_p1 = z.c;
                }
                z.c = v_2;
            }
            break 'l1;
        }
        z.c = v_1;
        {
            ret = out_grouping_u(z, &G_V, 97, 369, 1);
            if (ret < 0) {
                return 0;
            }
            z.c += ret;
        }
        z.x.i_p1 = z.c;
        break 'l1;
    }
    return 1;
}

fn r_R1(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= z.c) as i32);
}

fn r_v_ending(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 161) && ((z.p[(z.c - 1) as usize] as i32) != 169)))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_0, None);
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
                    ret = slice_from_s(z, 1, &S_0);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 1, &S_1);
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

fn r_double(z: &mut Z) -> i32 {
    let mut v_1: i32 = 0;
    {
        v_1 = (z.l - z.c);
        if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((106790108 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            return 0;
        }
        if !(find_among_b(z, &A_1, None) != 0) {
            return 0;
        }
        z.c = (z.l - v_1);
    }
    return 1;
}

fn r_undouble(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
        if (ret < 0) {
            return 0;
        }
        z.c = ret;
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

fn r_instrum(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 108)) {
        return 0;
    }
    if !(find_among_b(z, &A_2, None) != 0) {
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
        ret = r_double(z);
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
    return r_undouble(z);
}

fn r_case(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_3, None) != 0) {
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
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return r_v_ending(z);
}

fn r_case_special(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 2) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 110) && ((z.p[(z.c - 1) as usize] as i32) != 116)))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_4, None);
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
                    ret = slice_from_s(z, 1, &S_2);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 1, &S_3);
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

fn r_case_other(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 3) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 108)) {
        return 0;
    }
    among_var = find_among_b(z, &A_5, None);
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
                    ret = slice_from_s(z, 1, &S_4);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 1, &S_5);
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

fn r_factive(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 161) && ((z.p[(z.c - 1) as usize] as i32) != 169)))
    {
        return 0;
    }
    if !(find_among_b(z, &A_6, None) != 0) {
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
        ret = r_double(z);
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
    return r_undouble(z);
}

fn r_plural(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 107)) {
        return 0;
    }
    among_var = find_among_b(z, &A_7, None);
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
                    ret = slice_from_s(z, 1, &S_6);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 1, &S_7);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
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

fn r_owned(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 105) && ((z.p[(z.c - 1) as usize] as i32) != 169)))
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
                    ret = slice_from_s(z, 1, &S_8);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 1, &S_9);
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

fn r_sing_owner(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_9, None);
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
                    ret = slice_from_s(z, 1, &S_10);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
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

fn r_plur_owner(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((10768 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_10, None);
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
                    ret = slice_from_s(z, 1, &S_12);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 1, &S_13);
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
    let mut v_10: i32 = 0;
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
            ret = r_mark_regions(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_1;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_2 = (z.l - z.c);
        {
            ret = r_instrum(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        {
            ret = r_case(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        {
            ret = r_case_special(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_4);
    }
    {
        v_5 = (z.l - z.c);
        {
            ret = r_case_other(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_5);
    }
    {
        v_6 = (z.l - z.c);
        {
            ret = r_factive(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_6);
    }
    {
        v_7 = (z.l - z.c);
        {
            ret = r_owned(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_7);
    }
    {
        v_8 = (z.l - z.c);
        {
            ret = r_sing_owner(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_8);
    }
    {
        v_9 = (z.l - z.c);
        {
            ret = r_plur_owner(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_9);
    }
    {
        v_10 = (z.l - z.c);
        {
            ret = r_plural(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_10);
    }
    z.c = z.lb;
    return 1;
}
