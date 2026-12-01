//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_english.c`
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
    pub b_Y_found: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 1] = [89];
static S_1: [u8; 1] = [89];
static S_2: [u8; 4] = [112, 97, 115, 116];
static S_3: [u8; 2] = [115, 115];
static S_4: [u8; 1] = [105];
static S_5: [u8; 2] = [105, 101];
static S_6: [u8; 2] = [101, 101];
static S_7: [u8; 2] = [105, 101];
static S_8: [u8; 1] = [101];
static S_9: [u8; 1] = [101];
static S_10: [u8; 1] = [105];
static S_11: [u8; 4] = [116, 105, 111, 110];
static S_12: [u8; 4] = [101, 110, 99, 101];
static S_13: [u8; 4] = [97, 110, 99, 101];
static S_14: [u8; 4] = [97, 98, 108, 101];
static S_15: [u8; 3] = [101, 110, 116];
static S_16: [u8; 3] = [105, 122, 101];
static S_17: [u8; 3] = [97, 116, 101];
static S_18: [u8; 2] = [97, 108];
static S_19: [u8; 3] = [102, 117, 108];
static S_20: [u8; 3] = [111, 117, 115];
static S_21: [u8; 3] = [105, 118, 101];
static S_22: [u8; 3] = [98, 108, 101];
static S_23: [u8; 2] = [111, 103];
static S_24: [u8; 2] = [111, 103];
static S_25: [u8; 4] = [108, 101, 115, 115];
static S_26: [u8; 4] = [116, 105, 111, 110];
static S_27: [u8; 3] = [97, 116, 101];
static S_28: [u8; 2] = [97, 108];
static S_29: [u8; 2] = [105, 99];
static S_30: [u8; 3] = [115, 107, 105];
static S_31: [u8; 3] = [115, 107, 121];
static S_32: [u8; 3] = [105, 100, 108];
static S_33: [u8; 5] = [103, 101, 110, 116, 108];
static S_34: [u8; 4] = [117, 103, 108, 105];
static S_35: [u8; 5] = [101, 97, 114, 108, 105];
static S_36: [u8; 4] = [111, 110, 108, 105];
static S_37: [u8; 5] = [115, 105, 110, 103, 108];
static S_38: [u8; 1] = [121];
static S_0_0: [u8; 5] = [97, 114, 115, 101, 110];
static S_0_1: [u8; 6] = [99, 111, 109, 109, 117, 110];
static S_0_2: [u8; 5] = [101, 109, 101, 114, 103];
static S_0_3: [u8; 5] = [103, 101, 110, 101, 114];
static S_0_4: [u8; 5] = [105, 110, 116, 101, 114];
static S_0_5: [u8; 5] = [108, 97, 116, 101, 114];
static S_0_6: [u8; 5] = [111, 114, 103, 97, 110];
static S_0_7: [u8; 4] = [112, 97, 115, 116];
static S_0_8: [u8; 7] = [117, 110, 105, 118, 101, 114, 115];
static S_1_0: [u8; 1] = [39];
static S_1_1: [u8; 3] = [39, 115, 39];
static S_1_2: [u8; 2] = [39, 115];
static S_2_0: [u8; 3] = [105, 101, 100];
static S_2_1: [u8; 1] = [115];
static S_2_2: [u8; 3] = [105, 101, 115];
static S_2_3: [u8; 4] = [115, 115, 101, 115];
static S_2_4: [u8; 2] = [115, 115];
static S_2_5: [u8; 2] = [117, 115];
static S_3_0: [u8; 4] = [115, 117, 99, 99];
static S_3_1: [u8; 4] = [112, 114, 111, 99];
static S_3_2: [u8; 3] = [101, 120, 99];
static S_4_0: [u8; 4] = [101, 118, 101, 110];
static S_4_1: [u8; 4] = [99, 97, 110, 110];
static S_4_2: [u8; 3] = [105, 110, 110];
static S_4_3: [u8; 4] = [101, 97, 114, 114];
static S_4_4: [u8; 4] = [104, 101, 114, 114];
static S_4_5: [u8; 3] = [111, 117, 116];
static S_4_6: [u8; 1] = [121];
static S_5_1: [u8; 2] = [101, 100];
static S_5_2: [u8; 3] = [101, 101, 100];
static S_5_3: [u8; 3] = [105, 110, 103];
static S_5_4: [u8; 4] = [101, 100, 108, 121];
static S_5_5: [u8; 5] = [101, 101, 100, 108, 121];
static S_5_6: [u8; 5] = [105, 110, 103, 108, 121];
static S_6_1: [u8; 2] = [98, 98];
static S_6_2: [u8; 2] = [100, 100];
static S_6_3: [u8; 2] = [102, 102];
static S_6_4: [u8; 2] = [103, 103];
static S_6_5: [u8; 2] = [98, 108];
static S_6_6: [u8; 2] = [109, 109];
static S_6_7: [u8; 2] = [110, 110];
static S_6_8: [u8; 2] = [112, 112];
static S_6_9: [u8; 2] = [114, 114];
static S_6_10: [u8; 2] = [97, 116];
static S_6_11: [u8; 2] = [116, 116];
static S_6_12: [u8; 2] = [105, 122];
static S_7_0: [u8; 4] = [97, 110, 99, 105];
static S_7_1: [u8; 4] = [101, 110, 99, 105];
static S_7_2: [u8; 3] = [111, 103, 105];
static S_7_3: [u8; 2] = [108, 105];
static S_7_4: [u8; 3] = [98, 108, 105];
static S_7_5: [u8; 4] = [97, 98, 108, 105];
static S_7_6: [u8; 4] = [97, 108, 108, 105];
static S_7_7: [u8; 5] = [102, 117, 108, 108, 105];
static S_7_8: [u8; 6] = [108, 101, 115, 115, 108, 105];
static S_7_9: [u8; 5] = [111, 117, 115, 108, 105];
static S_7_10: [u8; 5] = [101, 110, 116, 108, 105];
static S_7_11: [u8; 5] = [97, 108, 105, 116, 105];
static S_7_12: [u8; 6] = [98, 105, 108, 105, 116, 105];
static S_7_13: [u8; 5] = [105, 118, 105, 116, 105];
static S_7_14: [u8; 6] = [116, 105, 111, 110, 97, 108];
static S_7_15: [u8; 7] = [97, 116, 105, 111, 110, 97, 108];
static S_7_16: [u8; 5] = [97, 108, 105, 115, 109];
static S_7_17: [u8; 5] = [97, 116, 105, 111, 110];
static S_7_18: [u8; 7] = [105, 122, 97, 116, 105, 111, 110];
static S_7_19: [u8; 4] = [105, 122, 101, 114];
static S_7_20: [u8; 4] = [97, 116, 111, 114];
static S_7_21: [u8; 7] = [105, 118, 101, 110, 101, 115, 115];
static S_7_22: [u8; 7] = [102, 117, 108, 110, 101, 115, 115];
static S_7_23: [u8; 7] = [111, 117, 115, 110, 101, 115, 115];
static S_7_24: [u8; 5] = [111, 103, 105, 115, 116];
static S_8_0: [u8; 5] = [105, 99, 97, 116, 101];
static S_8_1: [u8; 5] = [97, 116, 105, 118, 101];
static S_8_2: [u8; 5] = [97, 108, 105, 122, 101];
static S_8_3: [u8; 5] = [105, 99, 105, 116, 105];
static S_8_4: [u8; 4] = [105, 99, 97, 108];
static S_8_5: [u8; 6] = [116, 105, 111, 110, 97, 108];
static S_8_6: [u8; 7] = [97, 116, 105, 111, 110, 97, 108];
static S_8_7: [u8; 3] = [102, 117, 108];
static S_8_8: [u8; 4] = [110, 101, 115, 115];
static S_9_0: [u8; 2] = [105, 99];
static S_9_1: [u8; 4] = [97, 110, 99, 101];
static S_9_2: [u8; 4] = [101, 110, 99, 101];
static S_9_3: [u8; 4] = [97, 98, 108, 101];
static S_9_4: [u8; 4] = [105, 98, 108, 101];
static S_9_5: [u8; 3] = [97, 116, 101];
static S_9_6: [u8; 3] = [105, 118, 101];
static S_9_7: [u8; 3] = [105, 122, 101];
static S_9_8: [u8; 3] = [105, 116, 105];
static S_9_9: [u8; 2] = [97, 108];
static S_9_10: [u8; 3] = [105, 115, 109];
static S_9_11: [u8; 3] = [105, 111, 110];
static S_9_12: [u8; 2] = [101, 114];
static S_9_13: [u8; 3] = [111, 117, 115];
static S_9_14: [u8; 3] = [97, 110, 116];
static S_9_15: [u8; 3] = [101, 110, 116];
static S_9_16: [u8; 4] = [109, 101, 110, 116];
static S_9_17: [u8; 5] = [101, 109, 101, 110, 116];
static S_10_0: [u8; 1] = [101];
static S_10_1: [u8; 1] = [108];
static S_11_0: [u8; 5] = [97, 110, 100, 101, 115];
static S_11_1: [u8; 5] = [97, 116, 108, 97, 115];
static S_11_2: [u8; 4] = [98, 105, 97, 115];
static S_11_3: [u8; 6] = [99, 111, 115, 109, 111, 115];
static S_11_4: [u8; 5] = [101, 97, 114, 108, 121];
static S_11_5: [u8; 6] = [103, 101, 110, 116, 108, 121];
static S_11_6: [u8; 4] = [104, 111, 119, 101];
static S_11_7: [u8; 4] = [105, 100, 108, 121];
static S_11_8: [u8; 4] = [110, 101, 119, 115];
static S_11_9: [u8; 4] = [111, 110, 108, 121];
static S_11_10: [u8; 6] = [115, 105, 110, 103, 108, 121];
static S_11_11: [u8; 5] = [115, 107, 105, 101, 115];
static S_11_12: [u8; 4] = [115, 107, 105, 115];
static S_11_13: [u8; 3] = [115, 107, 121];
static S_11_14: [u8; 4] = [117, 103, 108, 121];
static G_AEO: [u8; 2] = [17, 64];
static G_V: [u8; 4] = [17, 65, 16, 1];
static G_V_WXY: [u8; 5] = [1, 17, 65, 208, 1];
static G_VALID_LI: [u8; 3] = [55, 141, 2];
static A_0: [Among; 9] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: 0,
        result: -1,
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
    Among {
        s: &S_0_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_1: [Among; 3] = [
    Among {
        s: &S_1_0,
        substring_i: 0,
        result: 1,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_2: [Among; 6] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 2,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_4,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: -4,
        result: -1,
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
static A_4: [Among; 7] = [
    Among {
        s: &S_4_0,
        substring_i: 0,
        result: 2,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_3,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_4,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_5,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_5: [Among; 7] = [
    Among {
        s: &[],
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_5_1,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_5_2,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_3,
        substring_i: -3,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_5_4,
        substring_i: -4,
        result: 2,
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
        substring_i: -6,
        result: 2,
        function: 0,
    },
];
static A_6: [Among; 13] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_6_1,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_2,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_3,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_4,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_5,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_6,
        substring_i: -6,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_7,
        substring_i: -7,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_8,
        substring_i: -8,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_9,
        substring_i: -9,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_10,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_11,
        substring_i: -11,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_12,
        substring_i: -12,
        result: 1,
        function: 0,
    },
];
static A_7: [Among; 25] = [
    Among {
        s: &S_7_0,
        substring_i: 0,
        result: 3,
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
        result: 14,
        function: 0,
    },
    Among {
        s: &S_7_3,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_7_4,
        substring_i: -1,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_7_5,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_7_6,
        substring_i: -3,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_7_7,
        substring_i: -4,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_7_8,
        substring_i: -5,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_7_9,
        substring_i: -6,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_7_10,
        substring_i: -7,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_7_11,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_7_12,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_7_13,
        substring_i: 0,
        result: 11,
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
        substring_i: -1,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_7_16,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_7_17,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_7_18,
        substring_i: -1,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_7_19,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_7_20,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_7_21,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_7_22,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_7_23,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_7_24,
        substring_i: 0,
        result: 13,
        function: 0,
    },
];
static A_8: [Among; 9] = [
    Among {
        s: &S_8_0,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_8_1,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_8_2,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_8_3,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_8_4,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_8_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_8_6,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_8_7,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_8_8,
        substring_i: 0,
        result: 5,
        function: 0,
    },
];
static A_9: [Among; 18] = [
    Among {
        s: &S_9_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_1,
        substring_i: 0,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_8,
        substring_i: 0,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_11,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_9_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_16,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_9_17,
        substring_i: -1,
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
static A_11: [Among; 15] = [
    Among {
        s: &S_11_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_4,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_11_5,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_11_6,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_7,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_11_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_9,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_11_10,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_11_11,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_11_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_11_13,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_11_14,
        substring_i: 0,
        result: 5,
        function: 0,
    },
];

fn r_prelude(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    z.x.b_Y_found = 0;
    {
        v_1 = z.c;
        z.bra = z.c;
        'lab0: {
            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 39)) {
                break 'lab0;
            }
            z.c += 1;
            z.ket = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
        }
        z.c = v_1;
    }
    {
        v_2 = z.c;
        z.bra = z.c;
        'lab1: {
            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                break 'lab1;
            }
            z.c += 1;
            z.ket = z.c;
            {
                ret = slice_from_s(z, 1, &S_0);
                if (ret < 0) {
                    return ret;
                }
            }
            z.x.b_Y_found = 1;
        }
        z.c = v_2;
    }
    {
        v_3 = z.c;
        'l1: loop {
            v_4 = z.c;
            'lab3: {
                'l2: loop {
                    v_5 = z.c;
                    'lab4: {
                        if (in_grouping_u(z, &G_V, 97, 121, 0) != 0) {
                            break 'lab4;
                        }
                        z.bra = z.c;
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                            break 'lab4;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        z.c = v_5;
                        break 'l2;
                    }
                    z.c = v_5;
                    {
                        ret = skip_utf8(&z.p, z.c, z.l, 1);
                        if (ret < 0) {
                            break 'lab3;
                        }
                        z.c = ret;
                    }
                }
                {
                    ret = slice_from_s(z, 1, &S_1);
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.x.b_Y_found = 1;
                continue 'l1;
            }
            z.c = v_4;
            break 'l1;
        }
        z.c = v_3;
    }
    return 1;
}

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    z.x.i_p1 = z.l;
    z.x.i_p2 = z.l;
    {
        v_1 = z.c;
        'lab0: {
            'l1: loop {
                v_2 = z.c;
                'lab1: {
                    if ((((z.c + 3) >= z.l) || (((z.p[(z.c + 3) as usize] as i32) >> 5) != 3))
                        || !(((5513250 >> ((z.p[(z.c + 3) as usize] as i32) & 31)) & 1) != 0))
                    {
                        break 'lab1;
                    }
                    if !(find_among(z, &A_0, None) != 0) {
                        break 'lab1;
                    }
                    break 'l1;
                }
                z.c = v_2;
                {
                    ret = out_grouping_u(z, &G_V, 97, 121, 1);
                    if (ret < 0) {
                        break 'lab0;
                    }
                    z.c += ret;
                }
                {
                    ret = in_grouping_u(z, &G_V, 97, 121, 1);
                    if (ret < 0) {
                        break 'lab0;
                    }
                    z.c += ret;
                }
                break 'l1;
            }
            z.x.i_p1 = z.c;
            {
                ret = out_grouping_u(z, &G_V, 97, 121, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 121, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            z.x.i_p2 = z.c;
        }
        z.c = v_1;
    }
    return 1;
}

fn r_shortv(z: &mut Z) -> i32 {
    let mut v_1: i32 = 0;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            if (out_grouping_b_u(z, &G_V_WXY, 89, 121, 0) != 0) {
                break 'lab0;
            }
            if (in_grouping_b_u(z, &G_V, 97, 121, 0) != 0) {
                break 'lab0;
            }
            if (out_grouping_b_u(z, &G_V, 97, 121, 0) != 0) {
                break 'lab0;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        'lab1: {
            if (out_grouping_b_u(z, &G_V, 97, 121, 0) != 0) {
                break 'lab1;
            }
            if (in_grouping_b_u(z, &G_V, 97, 121, 0) != 0) {
                break 'lab1;
            }
            if (z.c > z.lb) {
                break 'lab1;
            }
            break 'l1;
        }
        z.c = (z.l - v_1);
        if !(eq_s_b(z, 4, &S_2) != 0) {
            return 0;
        }
        break 'l1;
    }
    return 1;
}

fn r_R1(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= z.c) as i32);
}

fn r_R2(z: &mut Z) -> i32 {
    return ((z.x.i_p2 <= z.c) as i32);
}

fn r_Step_1a(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        'lab0: {
            if ((z.c <= z.lb)
                || (((z.p[(z.c - 1) as usize] as i32) != 39)
                    && ((z.p[(z.c - 1) as usize] as i32) != 115)))
            {
                z.c = (z.l - v_1);
                break 'lab0;
            }
            if !(find_among_b(z, &A_1, None) != 0) {
                z.c = (z.l - v_1);
                break 'lab0;
            }
            z.bra = z.c;
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
        }
    }
    z.ket = z.c;
    if ((z.c <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 100) && ((z.p[(z.c - 1) as usize] as i32) != 115)))
    {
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
                {
                    ret = slice_from_s(z, 2, &S_3);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                'l2: loop {
                    v_2 = (z.l - z.c);
                    'lab1: {
                        {
                            ret = skip_b_utf8(&z.p, z.c, z.lb, 2);
                            if (ret < 0) {
                                break 'lab1;
                            }
                            z.c = ret;
                        }
                        {
                            ret = slice_from_s(z, 1, &S_4);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_2);
                    {
                        ret = slice_from_s(z, 2, &S_5);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                break 'l1;
            }
            3 => {
                {
                    ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                    if (ret < 0) {
                        return 0;
                    }
                    z.c = ret;
                }
                {
                    ret = out_grouping_b_u(z, &G_V, 97, 121, 1);
                    if (ret < 0) {
                        return 0;
                    }
                    z.c -= ret;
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

fn r_Step_1b(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((33554576 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        among_var = (-1);
    } else {
        among_var = find_among_b(z, &A_5, None);
    }
    z.bra = z.c;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            'l2: {
                match among_var {
                    1 => {
                        {
                            v_2 = (z.l - z.c);
                            'lab1: {
                                {
                                    ret = r_R1(z);
                                    if (ret == 0) {
                                        break 'lab1;
                                    }
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                'l3: loop {
                                    v_3 = (z.l - z.c);
                                    'lab2: {
                                        if (((z.c - 2) <= z.lb)
                                            || ((z.p[(z.c - 1) as usize] as i32) != 99))
                                        {
                                            break 'lab2;
                                        }
                                        if !(find_among_b(z, &A_3, None) != 0) {
                                            break 'lab2;
                                        }
                                        if (z.c > z.lb) {
                                            break 'lab2;
                                        }
                                        break 'l3;
                                    }
                                    z.c = (z.l - v_3);
                                    {
                                        ret = slice_from_s(z, 2, &S_6);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                            }
                            z.c = (z.l - v_2);
                        }
                        break 'l2;
                    }
                    2 => {
                        break 'lab0;
                        break 'l2;
                    }
                    3 => {
                        if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                            || !(((34881536 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                        {
                            break 'lab0;
                        }
                        among_var = find_among_b(z, &A_4, None);
                        if !(among_var != 0) {
                            break 'lab0;
                        }
                        'l4: {
                            match among_var {
                                1 => {
                                    {
                                        v_4 = (z.l - z.c);
                                        if (out_grouping_b_u(z, &G_V, 97, 121, 0) != 0) {
                                            break 'lab0;
                                        }
                                        if (z.c > z.lb) {
                                            break 'lab0;
                                        }
                                        z.c = (z.l - v_4);
                                    }
                                    z.bra = z.c;
                                    {
                                        ret = slice_from_s(z, 2, &S_7);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l4;
                                }
                                2 => {
                                    if (z.c > z.lb) {
                                        break 'lab0;
                                    }
                                    break 'l4;
                                }
                                _ => {}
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
        {
            v_5 = (z.l - z.c);
            {
                ret = out_grouping_b_u(z, &G_V, 97, 121, 1);
                if (ret < 0) {
                    return 0;
                }
                z.c -= ret;
            }
            z.c = (z.l - v_5);
        }
        {
            ret = slice_del(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.ket = z.c;
        z.bra = z.c;
        {
            v_6 = (z.l - z.c);
            if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                || !(((68514004 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                among_var = 3;
            } else {
                among_var = find_among_b(z, &A_6, None);
            }
            'l5: {
                match among_var {
                    1 => {
                        {
                            ret = slice_from_s(z, 1, &S_8);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        return 0;
                        break 'l5;
                    }
                    2 => {
                        {
                            v_7 = (z.l - z.c);
                            'lab3: {
                                if (in_grouping_b_u(z, &G_AEO, 97, 111, 0) != 0) {
                                    break 'lab3;
                                }
                                if (z.c > z.lb) {
                                    break 'lab3;
                                }
                                return 0;
                            }
                            z.c = (z.l - v_7);
                        }
                        break 'l5;
                    }
                    3 => {
                        if (z.c != z.x.i_p1) {
                            return 0;
                        }
                        {
                            v_8 = (z.l - z.c);
                            {
                                ret = r_shortv(z);
                                if (ret <= 0) {
                                    return ret;
                                }
                            }
                            z.c = (z.l - v_8);
                        }
                        {
                            ret = slice_from_s(z, 1, &S_9);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        return 0;
                        break 'l5;
                    }
                    _ => {}
                }
            }
            z.c = (z.l - v_6);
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
        break 'l1;
    }
    return 1;
}

fn r_Step_1c(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 121)) {
                break 'lab0;
            }
            z.c -= 1;
            break 'l1;
        }
        z.c = (z.l - v_1);
        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 89)) {
            return 0;
        }
        z.c -= 1;
        break 'l1;
    }
    z.bra = z.c;
    if (out_grouping_b_u(z, &G_V, 97, 121, 0) != 0) {
        return 0;
    }
    'lab1: {
        if (z.c > z.lb) {
            break 'lab1;
        }
        return 0;
    }
    {
        ret = slice_from_s(z, 1, &S_10);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_Step_2(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((1864192 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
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
                    ret = slice_from_s(z, 4, &S_11);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 4, &S_12);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 4, &S_13);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 4, &S_14);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = slice_from_s(z, 3, &S_15);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = slice_from_s(z, 3, &S_16);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            7 => {
                {
                    ret = slice_from_s(z, 3, &S_17);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            8 => {
                {
                    ret = slice_from_s(z, 2, &S_18);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            9 => {
                {
                    ret = slice_from_s(z, 3, &S_19);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            10 => {
                {
                    ret = slice_from_s(z, 3, &S_20);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            11 => {
                {
                    ret = slice_from_s(z, 3, &S_21);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            12 => {
                {
                    ret = slice_from_s(z, 3, &S_22);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            13 => {
                {
                    ret = slice_from_s(z, 2, &S_23);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            14 => {
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 108)) {
                    return 0;
                }
                z.c -= 1;
                {
                    ret = slice_from_s(z, 2, &S_24);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            15 => {
                {
                    ret = slice_from_s(z, 4, &S_25);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            16 => {
                if (in_grouping_b_u(z, &G_VALID_LI, 99, 116, 0) != 0) {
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
            _ => {}
        }
    }
    return 1;
}

fn r_Step_3(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((528928 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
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
                    ret = slice_from_s(z, 4, &S_26);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 3, &S_27);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 2, &S_28);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 2, &S_29);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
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
            _ => {}
        }
    }
    return 1;
}

fn r_Step_4(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((1864232 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_9, None);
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
                'l2: loop {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 115)) {
                            break 'lab0;
                        }
                        z.c -= 1;
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 116)) {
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
            _ => {}
        }
    }
    return 1;
}

fn r_Step_5(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    if ((z.c <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 101) && ((z.p[(z.c - 1) as usize] as i32) != 108)))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_10, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                'l2: loop {
                    'lab0: {
                        {
                            ret = r_R2(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    {
                        ret = r_R1(z);
                        if (ret <= 0) {
                            return ret;
                        }
                    }
                    {
                        v_1 = (z.l - z.c);
                        'lab1: {
                            {
                                ret = r_shortv(z);
                                if (ret == 0) {
                                    break 'lab1;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            return 0;
                        }
                        z.c = (z.l - v_1);
                    }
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
                    ret = r_R2(z);
                    if (ret <= 0) {
                        return ret;
                    }
                }
                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 108)) {
                    return 0;
                }
                z.c -= 1;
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

fn r_exception1(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.bra = z.c;
    if ((((z.c + 2) >= z.l) || (((z.p[(z.c + 2) as usize] as i32) >> 5) != 3))
        || !(((42750482 >> ((z.p[(z.c + 2) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among(z, &A_11, None);
    if !(among_var != 0) {
        return 0;
    }
    z.ket = z.c;
    if (z.c < z.l) {
        return 0;
    }
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 3, &S_30);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 3, &S_31);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 3, &S_32);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 5, &S_33);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = slice_from_s(z, 4, &S_34);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = slice_from_s(z, 5, &S_35);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            7 => {
                {
                    ret = slice_from_s(z, 4, &S_36);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            8 => {
                {
                    ret = slice_from_s(z, 5, &S_37);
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

fn r_postlude(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    if !(z.x.b_Y_found != 0) {
        return 0;
    }
    'l1: loop {
        v_1 = z.c;
        'lab0: {
            'l2: loop {
                v_2 = z.c;
                z.bra = z.c;
                'lab1: {
                    if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 89)) {
                        break 'lab1;
                    }
                    z.c += 1;
                    z.ket = z.c;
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
            {
                ret = slice_from_s(z, 1, &S_38);
                if (ret < 0) {
                    return ret;
                }
            }
            continue 'l1;
        }
        z.c = v_1;
        break 'l1;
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
    'l1: loop {
        v_1 = z.c;
        'lab0: {
            {
                ret = r_exception1(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l1;
        }
        z.c = v_1;
        'lab1: {
            {
                v_2 = z.c;
                'lab2: {
                    {
                        ret = skip_utf8(&z.p, z.c, z.l, 3);
                        if (ret < 0) {
                            break 'lab2;
                        }
                        z.c = ret;
                    }
                    break 'lab1;
                }
                z.c = v_2;
            }
            break 'l1;
        }
        z.c = v_1;
        {
            ret = r_prelude(z);
            if (ret < 0) {
                return ret;
            }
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
            {
                ret = r_Step_1a(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_3);
        }
        {
            v_4 = (z.l - z.c);
            {
                ret = r_Step_1b(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_4);
        }
        {
            v_5 = (z.l - z.c);
            {
                ret = r_Step_1c(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_5);
        }
        {
            v_6 = (z.l - z.c);
            {
                ret = r_Step_2(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_6);
        }
        {
            v_7 = (z.l - z.c);
            {
                ret = r_Step_3(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_7);
        }
        {
            v_8 = (z.l - z.c);
            {
                ret = r_Step_4(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_8);
        }
        {
            v_9 = (z.l - z.c);
            {
                ret = r_Step_5(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_9);
        }
        z.c = z.lb;
        {
            v_10 = z.c;
            {
                ret = r_postlude(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = v_10;
        }
        break 'l1;
    }
    return 1;
}
