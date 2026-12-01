//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_hindi.c`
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

static S_0_0: [u8; 3] = [224, 165, 128];
static S_0_1: [u8; 12] = [224, 165, 130, 224, 164, 130, 224, 164, 151, 224, 165, 128];
static S_0_2: [u8; 12] = [224, 165, 135, 224, 164, 130, 224, 164, 151, 224, 165, 128];
static S_0_3: [u8; 12] = [224, 164, 138, 224, 164, 130, 224, 164, 151, 224, 165, 128];
static S_0_4: [u8; 15] = [
    224, 164, 134, 224, 164, 138, 224, 164, 130, 224, 164, 151, 224, 165, 128,
];
static S_0_5: [u8; 15] = [
    224, 164, 190, 224, 164, 138, 224, 164, 130, 224, 164, 151, 224, 165, 128,
];
static S_0_6: [u8; 12] = [224, 164, 143, 224, 164, 130, 224, 164, 151, 224, 165, 128];
static S_0_7: [u8; 15] = [
    224, 164, 134, 224, 164, 143, 224, 164, 130, 224, 164, 151, 224, 165, 128,
];
static S_0_8: [u8; 15] = [
    224, 164, 190, 224, 164, 143, 224, 164, 130, 224, 164, 151, 224, 165, 128,
];
static S_0_9: [u8; 9] = [224, 165, 135, 224, 164, 151, 224, 165, 128];
static S_0_10: [u8; 9] = [224, 165, 139, 224, 164, 151, 224, 165, 128];
static S_0_11: [u8; 9] = [224, 164, 143, 224, 164, 151, 224, 165, 128];
static S_0_12: [u8; 12] = [224, 164, 134, 224, 164, 143, 224, 164, 151, 224, 165, 128];
static S_0_13: [u8; 12] = [224, 164, 190, 224, 164, 143, 224, 164, 151, 224, 165, 128];
static S_0_14: [u8; 9] = [224, 164, 147, 224, 164, 151, 224, 165, 128];
static S_0_15: [u8; 12] = [224, 164, 134, 224, 164, 147, 224, 164, 151, 224, 165, 128];
static S_0_16: [u8; 12] = [224, 164, 190, 224, 164, 147, 224, 164, 151, 224, 165, 128];
static S_0_17: [u8; 6] = [224, 164, 164, 224, 165, 128];
static S_0_18: [u8; 9] = [224, 164, 133, 224, 164, 164, 224, 165, 128];
static S_0_19: [u8; 9] = [224, 164, 134, 224, 164, 164, 224, 165, 128];
static S_0_20: [u8; 9] = [224, 164, 190, 224, 164, 164, 224, 165, 128];
static S_0_21: [u8; 6] = [224, 164, 168, 224, 165, 128];
static S_0_22: [u8; 9] = [224, 164, 133, 224, 164, 168, 224, 165, 128];
static S_0_23: [u8; 6] = [224, 164, 134, 224, 164, 129];
static S_0_24: [u8; 6] = [224, 164, 190, 224, 164, 129];
static S_0_25: [u8; 12] = [224, 164, 135, 224, 164, 175, 224, 164, 190, 224, 164, 129];
static S_0_26: [u8; 15] = [
    224, 164, 134, 224, 164, 135, 224, 164, 175, 224, 164, 190, 224, 164, 129,
];
static S_0_27: [u8; 15] = [
    224, 164, 190, 224, 164, 135, 224, 164, 175, 224, 164, 190, 224, 164, 129,
];
static S_0_28: [u8; 12] = [224, 164, 191, 224, 164, 175, 224, 164, 190, 224, 164, 129];
static S_0_29: [u8; 3] = [224, 165, 129];
static S_0_30: [u8; 6] = [224, 165, 128, 224, 164, 130];
static S_0_31: [u8; 9] = [224, 164, 164, 224, 165, 128, 224, 164, 130];
static S_0_32: [u8; 12] = [224, 164, 133, 224, 164, 164, 224, 165, 128, 224, 164, 130];
static S_0_33: [u8; 12] = [224, 164, 134, 224, 164, 164, 224, 165, 128, 224, 164, 130];
static S_0_34: [u8; 12] = [224, 164, 190, 224, 164, 164, 224, 165, 128, 224, 164, 130];
static S_0_35: [u8; 6] = [224, 164, 134, 224, 164, 130];
static S_0_36: [u8; 9] = [224, 165, 129, 224, 164, 134, 224, 164, 130];
static S_0_37: [u8; 9] = [224, 164, 137, 224, 164, 134, 224, 164, 130];
static S_0_38: [u8; 6] = [224, 165, 135, 224, 164, 130];
static S_0_39: [u8; 6] = [224, 164, 136, 224, 164, 130];
static S_0_40: [u8; 9] = [224, 164, 134, 224, 164, 136, 224, 164, 130];
static S_0_41: [u8; 9] = [224, 164, 190, 224, 164, 136, 224, 164, 130];
static S_0_42: [u8; 6] = [224, 165, 139, 224, 164, 130];
static S_0_43: [u8; 12] = [224, 164, 135, 224, 164, 175, 224, 165, 139, 224, 164, 130];
static S_0_44: [u8; 15] = [
    224, 164, 134, 224, 164, 135, 224, 164, 175, 224, 165, 139, 224, 164, 130,
];
static S_0_45: [u8; 15] = [
    224, 164, 190, 224, 164, 135, 224, 164, 175, 224, 165, 139, 224, 164, 130,
];
static S_0_46: [u8; 12] = [224, 164, 191, 224, 164, 175, 224, 165, 139, 224, 164, 130];
static S_0_47: [u8; 6] = [224, 164, 143, 224, 164, 130];
static S_0_48: [u8; 9] = [224, 165, 129, 224, 164, 143, 224, 164, 130];
static S_0_49: [u8; 9] = [224, 164, 134, 224, 164, 143, 224, 164, 130];
static S_0_50: [u8; 9] = [224, 164, 137, 224, 164, 143, 224, 164, 130];
static S_0_51: [u8; 9] = [224, 164, 190, 224, 164, 143, 224, 164, 130];
static S_0_52: [u8; 12] = [224, 164, 164, 224, 164, 190, 224, 164, 143, 224, 164, 130];
static S_0_53: [u8; 15] = [
    224, 164, 133, 224, 164, 164, 224, 164, 190, 224, 164, 143, 224, 164, 130,
];
static S_0_54: [u8; 12] = [224, 164, 168, 224, 164, 190, 224, 164, 143, 224, 164, 130];
static S_0_55: [u8; 15] = [
    224, 164, 133, 224, 164, 168, 224, 164, 190, 224, 164, 143, 224, 164, 130,
];
static S_0_56: [u8; 6] = [224, 164, 147, 224, 164, 130];
static S_0_57: [u8; 9] = [224, 165, 129, 224, 164, 147, 224, 164, 130];
static S_0_58: [u8; 9] = [224, 164, 134, 224, 164, 147, 224, 164, 130];
static S_0_59: [u8; 9] = [224, 164, 137, 224, 164, 147, 224, 164, 130];
static S_0_60: [u8; 9] = [224, 164, 190, 224, 164, 147, 224, 164, 130];
static S_0_61: [u8; 12] = [224, 164, 164, 224, 164, 190, 224, 164, 147, 224, 164, 130];
static S_0_62: [u8; 15] = [
    224, 164, 133, 224, 164, 164, 224, 164, 190, 224, 164, 147, 224, 164, 130,
];
static S_0_63: [u8; 12] = [224, 164, 168, 224, 164, 190, 224, 164, 147, 224, 164, 130];
static S_0_64: [u8; 15] = [
    224, 164, 133, 224, 164, 168, 224, 164, 190, 224, 164, 147, 224, 164, 130,
];
static S_0_65: [u8; 6] = [224, 164, 190, 224, 164, 130];
static S_0_66: [u8; 12] = [224, 164, 135, 224, 164, 175, 224, 164, 190, 224, 164, 130];
static S_0_67: [u8; 15] = [
    224, 164, 134, 224, 164, 135, 224, 164, 175, 224, 164, 190, 224, 164, 130,
];
static S_0_68: [u8; 15] = [
    224, 164, 190, 224, 164, 135, 224, 164, 175, 224, 164, 190, 224, 164, 130,
];
static S_0_69: [u8; 12] = [224, 164, 191, 224, 164, 175, 224, 164, 190, 224, 164, 130];
static S_0_70: [u8; 3] = [224, 165, 130];
static S_0_71: [u8; 3] = [224, 164, 133];
static S_0_72: [u8; 3] = [224, 164, 134];
static S_0_73: [u8; 3] = [224, 164, 135];
static S_0_74: [u8; 3] = [224, 165, 135];
static S_0_75: [u8; 12] = [224, 165, 135, 224, 164, 130, 224, 164, 151, 224, 165, 135];
static S_0_76: [u8; 12] = [224, 164, 143, 224, 164, 130, 224, 164, 151, 224, 165, 135];
static S_0_77: [u8; 15] = [
    224, 164, 134, 224, 164, 143, 224, 164, 130, 224, 164, 151, 224, 165, 135,
];
static S_0_78: [u8; 15] = [
    224, 164, 190, 224, 164, 143, 224, 164, 130, 224, 164, 151, 224, 165, 135,
];
static S_0_79: [u8; 9] = [224, 165, 139, 224, 164, 151, 224, 165, 135];
static S_0_80: [u8; 9] = [224, 164, 147, 224, 164, 151, 224, 165, 135];
static S_0_81: [u8; 12] = [224, 164, 134, 224, 164, 147, 224, 164, 151, 224, 165, 135];
static S_0_82: [u8; 12] = [224, 164, 190, 224, 164, 147, 224, 164, 151, 224, 165, 135];
static S_0_83: [u8; 6] = [224, 164, 164, 224, 165, 135];
static S_0_84: [u8; 9] = [224, 164, 133, 224, 164, 164, 224, 165, 135];
static S_0_85: [u8; 9] = [224, 164, 134, 224, 164, 164, 224, 165, 135];
static S_0_86: [u8; 9] = [224, 164, 190, 224, 164, 164, 224, 165, 135];
static S_0_87: [u8; 6] = [224, 164, 168, 224, 165, 135];
static S_0_88: [u8; 9] = [224, 164, 133, 224, 164, 168, 224, 165, 135];
static S_0_89: [u8; 9] = [224, 164, 134, 224, 164, 168, 224, 165, 135];
static S_0_90: [u8; 9] = [224, 164, 190, 224, 164, 168, 224, 165, 135];
static S_0_91: [u8; 3] = [224, 164, 136];
static S_0_92: [u8; 6] = [224, 164, 134, 224, 164, 136];
static S_0_93: [u8; 6] = [224, 164, 190, 224, 164, 136];
static S_0_94: [u8; 3] = [224, 164, 137];
static S_0_95: [u8; 3] = [224, 164, 138];
static S_0_96: [u8; 3] = [224, 165, 139];
static S_0_97: [u8; 3] = [224, 165, 141];
static S_0_98: [u8; 3] = [224, 164, 143];
static S_0_99: [u8; 6] = [224, 164, 134, 224, 164, 143];
static S_0_100: [u8; 6] = [224, 164, 135, 224, 164, 143];
static S_0_101: [u8; 9] = [224, 164, 134, 224, 164, 135, 224, 164, 143];
static S_0_102: [u8; 9] = [224, 164, 190, 224, 164, 135, 224, 164, 143];
static S_0_103: [u8; 6] = [224, 164, 190, 224, 164, 143];
static S_0_104: [u8; 6] = [224, 164, 191, 224, 164, 143];
static S_0_105: [u8; 3] = [224, 164, 147];
static S_0_106: [u8; 6] = [224, 164, 134, 224, 164, 147];
static S_0_107: [u8; 6] = [224, 164, 190, 224, 164, 147];
static S_0_108: [u8; 6] = [224, 164, 149, 224, 164, 176];
static S_0_109: [u8; 9] = [224, 164, 133, 224, 164, 149, 224, 164, 176];
static S_0_110: [u8; 9] = [224, 164, 134, 224, 164, 149, 224, 164, 176];
static S_0_111: [u8; 9] = [224, 164, 190, 224, 164, 149, 224, 164, 176];
static S_0_112: [u8; 3] = [224, 164, 190];
static S_0_113: [u8; 12] = [224, 165, 130, 224, 164, 130, 224, 164, 151, 224, 164, 190];
static S_0_114: [u8; 12] = [224, 164, 138, 224, 164, 130, 224, 164, 151, 224, 164, 190];
static S_0_115: [u8; 15] = [
    224, 164, 134, 224, 164, 138, 224, 164, 130, 224, 164, 151, 224, 164, 190,
];
static S_0_116: [u8; 15] = [
    224, 164, 190, 224, 164, 138, 224, 164, 130, 224, 164, 151, 224, 164, 190,
];
static S_0_117: [u8; 9] = [224, 165, 135, 224, 164, 151, 224, 164, 190];
static S_0_118: [u8; 9] = [224, 164, 143, 224, 164, 151, 224, 164, 190];
static S_0_119: [u8; 12] = [224, 164, 134, 224, 164, 143, 224, 164, 151, 224, 164, 190];
static S_0_120: [u8; 12] = [224, 164, 190, 224, 164, 143, 224, 164, 151, 224, 164, 190];
static S_0_121: [u8; 6] = [224, 164, 164, 224, 164, 190];
static S_0_122: [u8; 9] = [224, 164, 133, 224, 164, 164, 224, 164, 190];
static S_0_123: [u8; 9] = [224, 164, 134, 224, 164, 164, 224, 164, 190];
static S_0_124: [u8; 9] = [224, 164, 190, 224, 164, 164, 224, 164, 190];
static S_0_125: [u8; 6] = [224, 164, 168, 224, 164, 190];
static S_0_126: [u8; 9] = [224, 164, 133, 224, 164, 168, 224, 164, 190];
static S_0_127: [u8; 9] = [224, 164, 134, 224, 164, 168, 224, 164, 190];
static S_0_128: [u8; 9] = [224, 164, 190, 224, 164, 168, 224, 164, 190];
static S_0_129: [u8; 9] = [224, 164, 134, 224, 164, 175, 224, 164, 190];
static S_0_130: [u8; 9] = [224, 164, 190, 224, 164, 175, 224, 164, 190];
static S_0_131: [u8; 3] = [224, 164, 191];
static G_CONSONANT: [u8; 10] = [255, 255, 255, 255, 159, 0, 0, 0, 248, 7];
static A_0: [Among; 132] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_4,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_6,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_7,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_8,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_9,
        substring_i: -9,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_10,
        substring_i: -10,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_11,
        substring_i: -11,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_12,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_13,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_14,
        substring_i: -14,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_15,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_16,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_17,
        substring_i: -17,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_18,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_19,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_20,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_21,
        substring_i: -21,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_22,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_23,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_24,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_25,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_26,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_27,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_28,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_29,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_30,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_31,
        substring_i: -1,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_32,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_33,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_34,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_35,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_36,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_37,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_38,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_39,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_40,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_41,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_42,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_43,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_44,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_45,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_46,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_47,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_48,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_49,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_50,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_51,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_52,
        substring_i: -1,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_53,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_54,
        substring_i: -3,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_55,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_56,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_57,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_58,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_59,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_60,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_61,
        substring_i: -1,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_62,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_63,
        substring_i: -3,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_64,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_65,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_66,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_67,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_68,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_69,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_70,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_71,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_72,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_73,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_74,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_75,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_76,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_77,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_78,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_79,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_80,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_81,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_82,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_83,
        substring_i: -9,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_84,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_85,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_86,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_87,
        substring_i: -13,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_88,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_89,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_90,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_91,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_92,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_93,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_94,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_95,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_96,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_97,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_98,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_99,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_100,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_101,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_102,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_103,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_104,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_105,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_106,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_107,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_108,
        substring_i: 0,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_109,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_110,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_111,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_112,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_113,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_114,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_115,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_116,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_117,
        substring_i: -5,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_118,
        substring_i: -6,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_119,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_120,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_121,
        substring_i: -9,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_122,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_123,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_124,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_125,
        substring_i: -13,
        result: -1,
        function: 1,
    },
    Among {
        s: &S_0_126,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_127,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_128,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_129,
        substring_i: -17,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_130,
        substring_i: -18,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_131,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];

fn r_CONSONANT(z: &mut Z) -> i32 {
    return (!(in_grouping_b_u(z, &G_CONSONANT, 2325, 2399, 0) != 0) as i32);
}

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    {
        ret = skip_utf8(&z.p, z.c, z.l, 1);
        if (ret < 0) {
            return 0;
        }
        z.c = ret;
    }
    z.lb = z.c;
    z.c = z.l;
    z.ket = z.c;
    if !(find_among_b(z, &A_0, Some(r_CONSONANT as Call)) != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.c = z.lb;
    return 1;
}
