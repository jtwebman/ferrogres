//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_nepali.c`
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
pub struct Local {}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 3] = [224, 164, 143];
static S_1: [u8; 3] = [224, 165, 135];
static S_2: [u8; 6] = [224, 164, 175, 224, 165, 140];
static S_3: [u8; 6] = [224, 164, 155, 224, 165, 140];
static S_4: [u8; 6] = [224, 164, 168, 224, 165, 140];
static S_5: [u8; 6] = [224, 164, 165, 224, 165, 135];
static S_6: [u8; 9] = [224, 164, 164, 224, 165, 141, 224, 164, 176];
static S_0_0: [u8; 6] = [224, 164, 149, 224, 165, 128];
static S_0_1: [u8; 9] = [224, 164, 178, 224, 164, 190, 224, 164, 135];
static S_0_2: [u8; 6] = [224, 164, 178, 224, 165, 135];
static S_0_3: [u8; 9] = [224, 164, 178, 224, 164, 190, 224, 164, 136];
static S_0_4: [u8; 6] = [224, 164, 149, 224, 165, 136];
static S_0_5: [u8; 12] = [224, 164, 184, 224, 164, 129, 224, 164, 151, 224, 165, 136];
static S_0_6: [u8; 6] = [224, 164, 174, 224, 165, 136];
static S_0_7: [u8; 6] = [224, 164, 149, 224, 165, 139];
static S_0_8: [u8; 9] = [224, 164, 184, 224, 164, 129, 224, 164, 151];
static S_0_9: [u8; 9] = [224, 164, 184, 224, 164, 130, 224, 164, 151];
static S_0_10: [u8; 18] = [
    224, 164, 174, 224, 164, 190, 224, 164, 176, 224, 165, 141, 224, 164, 171, 224, 164, 164,
];
static S_0_11: [u8; 6] = [224, 164, 176, 224, 164, 164];
static S_0_12: [u8; 6] = [224, 164, 149, 224, 164, 190];
static S_0_13: [u8; 6] = [224, 164, 174, 224, 164, 190];
static S_0_14: [u8; 18] = [
    224, 164, 166, 224, 165, 141, 224, 164, 181, 224, 164, 190, 224, 164, 176, 224, 164, 190,
];
static S_0_15: [u8; 6] = [224, 164, 149, 224, 164, 191];
static S_0_16: [u8; 9] = [224, 164, 170, 224, 164, 155, 224, 164, 191];
static S_1_0: [u8; 3] = [224, 164, 129];
static S_1_1: [u8; 3] = [224, 164, 130];
static S_1_2: [u8; 3] = [224, 165, 136];
static S_2_0: [u8; 9] = [224, 165, 135, 224, 164, 149, 224, 165, 128];
static S_2_1: [u8; 9] = [224, 164, 143, 224, 164, 149, 224, 165, 128];
static S_2_2: [u8; 12] = [224, 164, 135, 224, 164, 143, 224, 164, 149, 224, 165, 128];
static S_2_3: [u8; 12] = [224, 164, 191, 224, 164, 143, 224, 164, 149, 224, 165, 128];
static S_2_4: [u8; 12] = [224, 164, 166, 224, 165, 135, 224, 164, 150, 224, 165, 128];
static S_2_5: [u8; 6] = [224, 164, 165, 224, 165, 128];
static S_2_6: [u8; 6] = [224, 164, 166, 224, 165, 128];
static S_2_7: [u8; 6] = [224, 164, 155, 224, 165, 129];
static S_2_8: [u8; 9] = [224, 165, 135, 224, 164, 155, 224, 165, 129];
static S_2_9: [u8; 12] = [224, 164, 168, 224, 165, 135, 224, 164, 155, 224, 165, 129];
static S_2_10: [u8; 9] = [224, 164, 143, 224, 164, 155, 224, 165, 129];
static S_2_11: [u8; 6] = [224, 164, 168, 224, 165, 129];
static S_2_12: [u8; 9] = [224, 164, 185, 224, 164, 176, 224, 165, 129];
static S_2_13: [u8; 9] = [224, 164, 185, 224, 164, 176, 224, 165, 130];
static S_2_14: [u8; 6] = [224, 164, 155, 224, 165, 135];
static S_2_15: [u8; 6] = [224, 164, 165, 224, 165, 135];
static S_2_16: [u8; 6] = [224, 164, 168, 224, 165, 135];
static S_2_17: [u8; 9] = [224, 165, 135, 224, 164, 149, 224, 165, 136];
static S_2_18: [u8; 12] = [224, 164, 168, 224, 165, 135, 224, 164, 149, 224, 165, 136];
static S_2_19: [u8; 9] = [224, 164, 143, 224, 164, 149, 224, 165, 136];
static S_2_20: [u8; 6] = [224, 164, 166, 224, 165, 136];
static S_2_21: [u8; 9] = [224, 164, 135, 224, 164, 166, 224, 165, 136];
static S_2_22: [u8; 9] = [224, 164, 191, 224, 164, 166, 224, 165, 136];
static S_2_23: [u8; 9] = [224, 165, 135, 224, 164, 149, 224, 165, 139];
static S_2_24: [u8; 12] = [224, 164, 168, 224, 165, 135, 224, 164, 149, 224, 165, 139];
static S_2_25: [u8; 9] = [224, 164, 143, 224, 164, 149, 224, 165, 139];
static S_2_26: [u8; 12] = [224, 164, 135, 224, 164, 143, 224, 164, 149, 224, 165, 139];
static S_2_27: [u8; 12] = [224, 164, 191, 224, 164, 143, 224, 164, 149, 224, 165, 139];
static S_2_28: [u8; 6] = [224, 164, 166, 224, 165, 139];
static S_2_29: [u8; 9] = [224, 164, 135, 224, 164, 166, 224, 165, 139];
static S_2_30: [u8; 9] = [224, 164, 191, 224, 164, 166, 224, 165, 139];
static S_2_31: [u8; 6] = [224, 164, 175, 224, 165, 139];
static S_2_32: [u8; 9] = [224, 164, 135, 224, 164, 175, 224, 165, 139];
static S_2_33: [u8; 12] = [224, 164, 165, 224, 165, 141, 224, 164, 175, 224, 165, 139];
static S_2_34: [u8; 9] = [224, 164, 173, 224, 164, 175, 224, 165, 139];
static S_2_35: [u8; 9] = [224, 164, 191, 224, 164, 175, 224, 165, 139];
static S_2_36: [u8; 12] = [224, 164, 165, 224, 164, 191, 224, 164, 175, 224, 165, 139];
static S_2_37: [u8; 12] = [224, 164, 166, 224, 164, 191, 224, 164, 175, 224, 165, 139];
static S_2_38: [u8; 6] = [224, 164, 155, 224, 165, 140];
static S_2_39: [u8; 9] = [224, 164, 135, 224, 164, 155, 224, 165, 140];
static S_2_40: [u8; 9] = [224, 165, 135, 224, 164, 155, 224, 165, 140];
static S_2_41: [u8; 12] = [224, 164, 168, 224, 165, 135, 224, 164, 155, 224, 165, 140];
static S_2_42: [u8; 9] = [224, 164, 143, 224, 164, 155, 224, 165, 140];
static S_2_43: [u8; 9] = [224, 164, 191, 224, 164, 155, 224, 165, 140];
static S_2_44: [u8; 6] = [224, 164, 175, 224, 165, 140];
static S_2_45: [u8; 12] = [224, 164, 155, 224, 165, 141, 224, 164, 175, 224, 165, 140];
static S_2_46: [u8; 12] = [224, 164, 165, 224, 165, 141, 224, 164, 175, 224, 165, 140];
static S_2_47: [u8; 12] = [224, 164, 165, 224, 164, 191, 224, 164, 175, 224, 165, 140];
static S_2_48: [u8; 9] = [224, 164, 155, 224, 164, 168, 224, 165, 141];
static S_2_49: [u8; 12] = [224, 164, 135, 224, 164, 155, 224, 164, 168, 224, 165, 141];
static S_2_50: [u8; 12] = [224, 165, 135, 224, 164, 155, 224, 164, 168, 224, 165, 141];
static S_2_51: [u8; 15] = [
    224, 164, 168, 224, 165, 135, 224, 164, 155, 224, 164, 168, 224, 165, 141,
];
static S_2_52: [u8; 12] = [224, 164, 143, 224, 164, 155, 224, 164, 168, 224, 165, 141];
static S_2_53: [u8; 12] = [224, 164, 191, 224, 164, 155, 224, 164, 168, 224, 165, 141];
static S_2_54: [u8; 12] = [224, 164, 178, 224, 164, 190, 224, 164, 168, 224, 165, 141];
static S_2_55: [u8; 12] = [224, 164, 155, 224, 164, 191, 224, 164, 168, 224, 165, 141];
static S_2_56: [u8; 12] = [224, 164, 165, 224, 164, 191, 224, 164, 168, 224, 165, 141];
static S_2_57: [u8; 9] = [224, 164, 170, 224, 164, 176, 224, 165, 141];
static S_2_58: [u8; 9] = [224, 164, 135, 224, 164, 184, 224, 165, 141];
static S_2_59: [u8; 15] = [
    224, 164, 165, 224, 164, 191, 224, 164, 135, 224, 164, 184, 224, 165, 141,
];
static S_2_60: [u8; 12] = [224, 164, 155, 224, 165, 135, 224, 164, 184, 224, 165, 141];
static S_2_61: [u8; 12] = [224, 164, 185, 224, 165, 139, 224, 164, 184, 224, 165, 141];
static S_2_62: [u8; 9] = [224, 164, 155, 224, 164, 184, 224, 165, 141];
static S_2_63: [u8; 12] = [224, 164, 135, 224, 164, 155, 224, 164, 184, 224, 165, 141];
static S_2_64: [u8; 12] = [224, 165, 135, 224, 164, 155, 224, 164, 184, 224, 165, 141];
static S_2_65: [u8; 15] = [
    224, 164, 168, 224, 165, 135, 224, 164, 155, 224, 164, 184, 224, 165, 141,
];
static S_2_66: [u8; 12] = [224, 164, 143, 224, 164, 155, 224, 164, 184, 224, 165, 141];
static S_2_67: [u8; 12] = [224, 164, 191, 224, 164, 155, 224, 164, 184, 224, 165, 141];
static S_2_68: [u8; 9] = [224, 164, 191, 224, 164, 184, 224, 165, 141];
static S_2_69: [u8; 12] = [224, 164, 165, 224, 164, 191, 224, 164, 184, 224, 165, 141];
static S_2_70: [u8; 9] = [224, 164, 165, 224, 164, 191, 224, 164, 143];
static S_2_71: [u8; 3] = [224, 164, 155];
static S_2_72: [u8; 6] = [224, 164, 135, 224, 164, 155];
static S_2_73: [u8; 6] = [224, 165, 135, 224, 164, 155];
static S_2_74: [u8; 9] = [224, 164, 168, 224, 165, 135, 224, 164, 155];
static S_2_75: [u8; 15] = [
    224, 164, 185, 224, 165, 129, 224, 164, 168, 224, 165, 135, 224, 164, 155,
];
static S_2_76: [u8; 15] = [
    224, 164, 185, 224, 165, 129, 224, 164, 168, 224, 165, 141, 224, 164, 155,
];
static S_2_77: [u8; 12] = [224, 164, 135, 224, 164, 168, 224, 165, 141, 224, 164, 155];
static S_2_78: [u8; 12] = [224, 164, 191, 224, 164, 168, 224, 165, 141, 224, 164, 155];
static S_2_79: [u8; 6] = [224, 164, 143, 224, 164, 155];
static S_2_80: [u8; 6] = [224, 164, 191, 224, 164, 155];
static S_2_81: [u8; 9] = [224, 165, 135, 224, 164, 149, 224, 164, 190];
static S_2_82: [u8; 12] = [224, 164, 168, 224, 165, 135, 224, 164, 149, 224, 164, 190];
static S_2_83: [u8; 9] = [224, 164, 143, 224, 164, 149, 224, 164, 190];
static S_2_84: [u8; 12] = [224, 164, 135, 224, 164, 143, 224, 164, 149, 224, 164, 190];
static S_2_85: [u8; 12] = [224, 164, 191, 224, 164, 143, 224, 164, 149, 224, 164, 190];
static S_2_86: [u8; 6] = [224, 164, 166, 224, 164, 190];
static S_2_87: [u8; 9] = [224, 164, 135, 224, 164, 166, 224, 164, 190];
static S_2_88: [u8; 9] = [224, 164, 191, 224, 164, 166, 224, 164, 190];
static S_2_89: [u8; 12] = [224, 164, 166, 224, 165, 135, 224, 164, 150, 224, 164, 191];
static S_2_90: [u8; 12] = [224, 164, 174, 224, 164, 190, 224, 164, 165, 224, 164, 191];
static A_0: [Among; 17] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: 2,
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
        result: 2,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_11,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_12,
        substring_i: 0,
        result: 2,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_16,
        substring_i: 0,
        result: 1,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_2,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];
static A_2: [Among; 91] = [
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
    Among {
        s: &S_2_2,
        substring_i: -1,
        result: 1,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: 0,
        result: 1,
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
    Among {
        s: &S_2_8,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_9,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_10,
        substring_i: -3,
        result: 1,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_14,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_15,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_16,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_18,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_19,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_20,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_21,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_22,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_23,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_24,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_26,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_27,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_28,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_29,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_30,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_31,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_32,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_33,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_34,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_35,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_36,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_37,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_38,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_39,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_40,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_41,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_42,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_43,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_44,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_45,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_46,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_47,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_48,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_49,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_50,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_51,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_52,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_53,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_54,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_55,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_56,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_57,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_58,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_59,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_60,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_61,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_62,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_63,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_64,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_65,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_66,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_67,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_68,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_69,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_70,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_71,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_72,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_73,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_74,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_75,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_76,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_77,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_78,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_79,
        substring_i: -8,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_80,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_81,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_82,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_83,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_84,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_85,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_86,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_87,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_88,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_89,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_90,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];

fn r_remove_category_1(z: &mut Z) -> i32 {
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
                        if !(eq_s_b(z, 3, &S_0) != 0) {
                            break 'lab0;
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    'lab1: {
                        if !(eq_s_b(z, 3, &S_1) != 0) {
                            break 'lab1;
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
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
            _ => {}
        }
    }
    return 1;
}

fn r_remove_category_2(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 2) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 4))
        || !(((262 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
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
                'l2: loop {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if !(eq_s_b(z, 6, &S_2) != 0) {
                            break 'lab0;
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    'lab1: {
                        if !(eq_s_b(z, 6, &S_3) != 0) {
                            break 'lab1;
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    'lab2: {
                        if !(eq_s_b(z, 6, &S_4) != 0) {
                            break 'lab2;
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    if !(eq_s_b(z, 6, &S_5) != 0) {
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
                if !(eq_s_b(z, 9, &S_6) != 0) {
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

fn r_remove_category_3(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if !(find_among_b(z, &A_2, None) != 0) {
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

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    z.lb = z.c;
    z.c = z.l;
    {
        v_1 = (z.l - z.c);
        {
            ret = r_remove_category_1(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_1);
    }
    'l1: loop {
        v_2 = (z.l - z.c);
        {
            v_3 = (z.l - z.c);
            {
                ret = r_remove_category_2(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = (z.l - v_3);
        }
        'lab0: {
            {
                ret = r_remove_category_3(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            continue 'l1;
        }
        z.c = (z.l - v_2);
        break 'l1;
    }
    z.c = z.lb;
    return 1;
}
