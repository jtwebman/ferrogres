//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_russian.c`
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
    pub i_pV: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 2] = [208, 176];
static S_1: [u8; 2] = [209, 143];
static S_2: [u8; 2] = [208, 176];
static S_3: [u8; 2] = [209, 143];
static S_4: [u8; 2] = [208, 176];
static S_5: [u8; 2] = [209, 143];
static S_6: [u8; 2] = [208, 189];
static S_7: [u8; 2] = [208, 189];
static S_8: [u8; 2] = [208, 189];
static S_9: [u8; 2] = [209, 145];
static S_10: [u8; 2] = [208, 181];
static S_11: [u8; 2] = [208, 184];
static S_0_0: [u8; 10] = [208, 178, 209, 136, 208, 184, 209, 129, 209, 140];
static S_0_1: [u8; 12] = [209, 139, 208, 178, 209, 136, 208, 184, 209, 129, 209, 140];
static S_0_2: [u8; 12] = [208, 184, 208, 178, 209, 136, 208, 184, 209, 129, 209, 140];
static S_0_3: [u8; 2] = [208, 178];
static S_0_4: [u8; 4] = [209, 139, 208, 178];
static S_0_5: [u8; 4] = [208, 184, 208, 178];
static S_0_6: [u8; 6] = [208, 178, 209, 136, 208, 184];
static S_0_7: [u8; 8] = [209, 139, 208, 178, 209, 136, 208, 184];
static S_0_8: [u8; 8] = [208, 184, 208, 178, 209, 136, 208, 184];
static S_1_0: [u8; 6] = [208, 181, 208, 188, 209, 131];
static S_1_1: [u8; 6] = [208, 190, 208, 188, 209, 131];
static S_1_2: [u8; 4] = [209, 139, 209, 133];
static S_1_3: [u8; 4] = [208, 184, 209, 133];
static S_1_4: [u8; 4] = [209, 131, 209, 142];
static S_1_5: [u8; 4] = [209, 142, 209, 142];
static S_1_6: [u8; 4] = [208, 181, 209, 142];
static S_1_7: [u8; 4] = [208, 190, 209, 142];
static S_1_8: [u8; 4] = [209, 143, 209, 143];
static S_1_9: [u8; 4] = [208, 176, 209, 143];
static S_1_10: [u8; 4] = [209, 139, 208, 181];
static S_1_11: [u8; 4] = [208, 181, 208, 181];
static S_1_12: [u8; 4] = [208, 184, 208, 181];
static S_1_13: [u8; 4] = [208, 190, 208, 181];
static S_1_14: [u8; 6] = [209, 139, 208, 188, 208, 184];
static S_1_15: [u8; 6] = [208, 184, 208, 188, 208, 184];
static S_1_16: [u8; 4] = [209, 139, 208, 185];
static S_1_17: [u8; 4] = [208, 181, 208, 185];
static S_1_18: [u8; 4] = [208, 184, 208, 185];
static S_1_19: [u8; 4] = [208, 190, 208, 185];
static S_1_20: [u8; 4] = [209, 139, 208, 188];
static S_1_21: [u8; 4] = [208, 181, 208, 188];
static S_1_22: [u8; 4] = [208, 184, 208, 188];
static S_1_23: [u8; 4] = [208, 190, 208, 188];
static S_1_24: [u8; 6] = [208, 181, 208, 179, 208, 190];
static S_1_25: [u8; 6] = [208, 190, 208, 179, 208, 190];
static S_2_0: [u8; 4] = [208, 178, 209, 136];
static S_2_1: [u8; 6] = [209, 139, 208, 178, 209, 136];
static S_2_2: [u8; 6] = [208, 184, 208, 178, 209, 136];
static S_2_3: [u8; 2] = [209, 137];
static S_2_4: [u8; 4] = [209, 142, 209, 137];
static S_2_5: [u8; 6] = [209, 131, 209, 142, 209, 137];
static S_2_6: [u8; 4] = [208, 181, 208, 188];
static S_2_7: [u8; 4] = [208, 189, 208, 189];
static S_3_0: [u8; 4] = [209, 129, 209, 140];
static S_3_1: [u8; 4] = [209, 129, 209, 143];
static S_4_0: [u8; 4] = [209, 139, 209, 130];
static S_4_1: [u8; 4] = [209, 142, 209, 130];
static S_4_2: [u8; 6] = [209, 131, 209, 142, 209, 130];
static S_4_3: [u8; 4] = [209, 143, 209, 130];
static S_4_4: [u8; 4] = [208, 181, 209, 130];
static S_4_5: [u8; 6] = [209, 131, 208, 181, 209, 130];
static S_4_6: [u8; 4] = [208, 184, 209, 130];
static S_4_7: [u8; 4] = [208, 189, 209, 139];
static S_4_8: [u8; 6] = [208, 181, 208, 189, 209, 139];
static S_4_9: [u8; 4] = [209, 130, 209, 140];
static S_4_10: [u8; 6] = [209, 139, 209, 130, 209, 140];
static S_4_11: [u8; 6] = [208, 184, 209, 130, 209, 140];
static S_4_12: [u8; 6] = [208, 181, 209, 136, 209, 140];
static S_4_13: [u8; 6] = [208, 184, 209, 136, 209, 140];
static S_4_14: [u8; 2] = [209, 142];
static S_4_15: [u8; 4] = [209, 131, 209, 142];
static S_4_16: [u8; 4] = [208, 187, 208, 176];
static S_4_17: [u8; 6] = [209, 139, 208, 187, 208, 176];
static S_4_18: [u8; 6] = [208, 184, 208, 187, 208, 176];
static S_4_19: [u8; 4] = [208, 189, 208, 176];
static S_4_20: [u8; 6] = [208, 181, 208, 189, 208, 176];
static S_4_21: [u8; 6] = [208, 181, 209, 130, 208, 181];
static S_4_22: [u8; 6] = [208, 184, 209, 130, 208, 181];
static S_4_23: [u8; 6] = [208, 185, 209, 130, 208, 181];
static S_4_24: [u8; 8] = [209, 131, 208, 185, 209, 130, 208, 181];
static S_4_25: [u8; 8] = [208, 181, 208, 185, 209, 130, 208, 181];
static S_4_26: [u8; 4] = [208, 187, 208, 184];
static S_4_27: [u8; 6] = [209, 139, 208, 187, 208, 184];
static S_4_28: [u8; 6] = [208, 184, 208, 187, 208, 184];
static S_4_29: [u8; 2] = [208, 185];
static S_4_30: [u8; 4] = [209, 131, 208, 185];
static S_4_31: [u8; 4] = [208, 181, 208, 185];
static S_4_32: [u8; 2] = [208, 187];
static S_4_33: [u8; 4] = [209, 139, 208, 187];
static S_4_34: [u8; 4] = [208, 184, 208, 187];
static S_4_35: [u8; 4] = [209, 139, 208, 188];
static S_4_36: [u8; 4] = [208, 181, 208, 188];
static S_4_37: [u8; 4] = [208, 184, 208, 188];
static S_4_38: [u8; 2] = [208, 189];
static S_4_39: [u8; 4] = [208, 181, 208, 189];
static S_4_40: [u8; 4] = [208, 187, 208, 190];
static S_4_41: [u8; 6] = [209, 139, 208, 187, 208, 190];
static S_4_42: [u8; 6] = [208, 184, 208, 187, 208, 190];
static S_4_43: [u8; 4] = [208, 189, 208, 190];
static S_4_44: [u8; 6] = [208, 181, 208, 189, 208, 190];
static S_4_45: [u8; 6] = [208, 189, 208, 189, 208, 190];
static S_5_0: [u8; 2] = [209, 131];
static S_5_1: [u8; 4] = [209, 143, 209, 133];
static S_5_2: [u8; 6] = [208, 184, 209, 143, 209, 133];
static S_5_3: [u8; 4] = [208, 176, 209, 133];
static S_5_4: [u8; 2] = [209, 139];
static S_5_5: [u8; 2] = [209, 140];
static S_5_6: [u8; 2] = [209, 142];
static S_5_7: [u8; 4] = [209, 140, 209, 142];
static S_5_8: [u8; 4] = [208, 184, 209, 142];
static S_5_9: [u8; 2] = [209, 143];
static S_5_10: [u8; 4] = [209, 140, 209, 143];
static S_5_11: [u8; 4] = [208, 184, 209, 143];
static S_5_12: [u8; 2] = [208, 176];
static S_5_13: [u8; 4] = [208, 181, 208, 178];
static S_5_14: [u8; 4] = [208, 190, 208, 178];
static S_5_15: [u8; 2] = [208, 181];
static S_5_16: [u8; 4] = [209, 140, 208, 181];
static S_5_17: [u8; 4] = [208, 184, 208, 181];
static S_5_18: [u8; 2] = [208, 184];
static S_5_19: [u8; 4] = [208, 181, 208, 184];
static S_5_20: [u8; 4] = [208, 184, 208, 184];
static S_5_21: [u8; 6] = [209, 143, 208, 188, 208, 184];
static S_5_22: [u8; 8] = [208, 184, 209, 143, 208, 188, 208, 184];
static S_5_23: [u8; 6] = [208, 176, 208, 188, 208, 184];
static S_5_24: [u8; 2] = [208, 185];
static S_5_25: [u8; 4] = [208, 181, 208, 185];
static S_5_26: [u8; 6] = [208, 184, 208, 181, 208, 185];
static S_5_27: [u8; 4] = [208, 184, 208, 185];
static S_5_28: [u8; 4] = [208, 190, 208, 185];
static S_5_29: [u8; 4] = [209, 143, 208, 188];
static S_5_30: [u8; 6] = [208, 184, 209, 143, 208, 188];
static S_5_31: [u8; 4] = [208, 176, 208, 188];
static S_5_32: [u8; 4] = [208, 181, 208, 188];
static S_5_33: [u8; 6] = [208, 184, 208, 181, 208, 188];
static S_5_34: [u8; 4] = [208, 190, 208, 188];
static S_5_35: [u8; 2] = [208, 190];
static S_6_0: [u8; 6] = [208, 190, 209, 129, 209, 130];
static S_6_1: [u8; 8] = [208, 190, 209, 129, 209, 130, 209, 140];
static S_7_0: [u8; 6] = [208, 181, 208, 185, 209, 136];
static S_7_1: [u8; 2] = [209, 140];
static S_7_2: [u8; 8] = [208, 181, 208, 185, 209, 136, 208, 181];
static S_7_3: [u8; 2] = [208, 189];
static G_V: [u8; 4] = [33, 65, 8, 232];
static A_0: [Among; 9] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: -2,
        result: 2,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: -2,
        result: 2,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: -2,
        result: 2,
        function: 0,
    },
];
static A_1: [Among; 26] = [
    Among {
        s: &S_1_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_3,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_4,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_5,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_12,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_13,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_19,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_20,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_21,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_22,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_23,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_24,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_2: [Among; 8] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: -2,
        result: 2,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_3: [Among; 2] = [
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
];
static A_4: [Among; 46] = [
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
        substring_i: -1,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_5,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_6,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_7,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_8,
        substring_i: -1,
        result: 2,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_11,
        substring_i: -2,
        result: 2,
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
        result: 2,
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
        substring_i: -1,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_18,
        substring_i: -2,
        result: 2,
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
        substring_i: -1,
        result: 2,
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
        result: 2,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_25,
        substring_i: -2,
        result: 2,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_28,
        substring_i: -2,
        result: 2,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_31,
        substring_i: -2,
        result: 2,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_34,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_35,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_36,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_37,
        substring_i: 0,
        result: 2,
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
        substring_i: -1,
        result: 2,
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
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_42,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_43,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_44,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_45,
        substring_i: -2,
        result: 1,
        function: 0,
    },
];
static A_5: [Among; 36] = [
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
        substring_i: -1,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_8,
        substring_i: -2,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_11,
        substring_i: -2,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_17,
        substring_i: -2,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_20,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_21,
        substring_i: -3,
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
        substring_i: -5,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_26,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_27,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_28,
        substring_i: -4,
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
        substring_i: -1,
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
        substring_i: -1,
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
static A_7: [Among; 4] = [
    Among {
        s: &S_7_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_7_1,
        substring_i: 0,
        result: 3,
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
        result: 2,
        function: 0,
    },
];

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.x.i_pV = z.l;
    z.x.i_p2 = z.l;
    {
        v_1 = z.c;
        'lab0: {
            {
                ret = out_grouping_u(z, &G_V, 1072, 1103, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            z.x.i_pV = z.c;
            {
                ret = in_grouping_u(z, &G_V, 1072, 1103, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                ret = out_grouping_u(z, &G_V, 1072, 1103, 1);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 1072, 1103, 1);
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

fn r_R2(z: &mut Z) -> i32 {
    return ((z.x.i_p2 <= z.c) as i32);
}

fn r_perfective_gerund(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_0, None);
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
                        if !(eq_s_b(z, 2, &S_0) != 0) {
                            break 'lab0;
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    if !(eq_s_b(z, 2, &S_1) != 0) {
                        return 0;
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

fn r_adjective(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_1, None) != 0) {
        return 0;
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

fn r_adjectival(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        ret = r_adjective(z);
        if (ret <= 0) {
            return ret;
        }
    }
    {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        among_var = find_among_b(z, &A_2, None);
        'lab0: {
            if !(among_var != 0) {
                z.c = (z.l - v_1);
                break 'lab0;
            }
            z.bra = z.c;
            'l1: {
                match among_var {
                    1 => {
                        'l2: loop {
                            v_2 = (z.l - z.c);
                            'lab1: {
                                if !(eq_s_b(z, 2, &S_2) != 0) {
                                    break 'lab1;
                                }
                                break 'l2;
                            }
                            z.c = (z.l - v_2);
                            if !(eq_s_b(z, 2, &S_3) != 0) {
                                z.c = (z.l - v_1);
                                break 'lab0;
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
        }
    }
    return 1;
}

fn r_reflexive(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 3) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 140) && ((z.p[(z.c - 1) as usize] as i32) != 143)))
    {
        return 0;
    }
    if !(find_among_b(z, &A_3, None) != 0) {
        return 0;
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

fn r_verb(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_4, None);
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
                        if !(eq_s_b(z, 2, &S_4) != 0) {
                            break 'lab0;
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    if !(eq_s_b(z, 2, &S_5) != 0) {
                        return 0;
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

fn r_noun(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_5, None) != 0) {
        return 0;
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

fn r_derivational(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 5) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 130) && ((z.p[(z.c - 1) as usize] as i32) != 140)))
    {
        return 0;
    }
    if !(find_among_b(z, &A_6, None) != 0) {
        return 0;
    }
    z.bra = z.c;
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
    return 1;
}

fn r_tidy_up(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_7, None);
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
                z.ket = z.c;
                if !(eq_s_b(z, 2, &S_6) != 0) {
                    return 0;
                }
                z.bra = z.c;
                if !(eq_s_b(z, 2, &S_7) != 0) {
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
            2 => {
                if !(eq_s_b(z, 2, &S_8) != 0) {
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
        'l1: loop {
            v_2 = z.c;
            'lab1: {
                'l2: loop {
                    v_3 = z.c;
                    z.bra = z.c;
                    'lab2: {
                        if !(eq_s(z, 2, &S_9) != 0) {
                            break 'lab2;
                        }
                        z.ket = z.c;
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
                {
                    ret = slice_from_s(z, 2, &S_10);
                    if (ret < 0) {
                        return ret;
                    }
                }
                continue 'l1;
            }
            z.c = v_2;
            break 'l1;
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
        if (z.c < z.x.i_pV) {
            return 0;
        }
        v_4 = z.lb;
        z.lb = z.x.i_pV;
        {
            v_5 = (z.l - z.c);
            'lab3: {
                'l3: loop {
                    v_6 = (z.l - z.c);
                    'lab4: {
                        {
                            ret = r_perfective_gerund(z);
                            if (ret == 0) {
                                break 'lab4;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l3;
                    }
                    z.c = (z.l - v_6);
                    {
                        v_7 = (z.l - z.c);
                        'lab5: {
                            {
                                ret = r_reflexive(z);
                                if (ret == 0) {
                                    z.c = (z.l - v_7);
                                    break 'lab5;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                        }
                    }
                    'l4: loop {
                        v_8 = (z.l - z.c);
                        'lab6: {
                            {
                                ret = r_adjectival(z);
                                if (ret == 0) {
                                    break 'lab6;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l4;
                        }
                        z.c = (z.l - v_8);
                        'lab7: {
                            {
                                ret = r_verb(z);
                                if (ret == 0) {
                                    break 'lab7;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l4;
                        }
                        z.c = (z.l - v_8);
                        {
                            ret = r_noun(z);
                            if (ret == 0) {
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l4;
                    }
                    break 'l3;
                }
            }
            z.c = (z.l - v_5);
        }
        {
            v_9 = (z.l - z.c);
            z.ket = z.c;
            'lab8: {
                if !(eq_s_b(z, 2, &S_11) != 0) {
                    z.c = (z.l - v_9);
                    break 'lab8;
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
        {
            v_10 = (z.l - z.c);
            {
                ret = r_derivational(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_10);
        }
        {
            v_11 = (z.l - z.c);
            {
                ret = r_tidy_up(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_11);
        }
        z.lb = v_4;
    }
    z.c = z.lb;
    return 1;
}
