//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_polish.c`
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

static S_0: [u8; 1] = [115];
static S_1: [u8; 1] = [115];
static S_2: [u8; 2] = [197, 130];
static S_3: [u8; 1] = [115];
static S_4: [u8; 1] = [99];
static S_5: [u8; 1] = [110];
static S_6: [u8; 1] = [115];
static S_7: [u8; 1] = [122];
static S_0_0: [u8; 7] = [98, 121, 197, 155, 99, 105, 101];
static S_0_1: [u8; 3] = [98, 121, 109];
static S_0_2: [u8; 2] = [98, 121];
static S_0_3: [u8; 6] = [98, 121, 197, 155, 109, 121];
static S_0_4: [u8; 4] = [98, 121, 197, 155];
static S_1_0: [u8; 3] = [196, 133, 99];
static S_1_1: [u8; 5] = [97, 106, 196, 133, 99];
static S_1_2: [u8; 5] = [115, 122, 196, 133, 99];
static S_1_3: [u8; 2] = [115, 122];
static S_1_4: [u8; 5] = [105, 101, 106, 115, 122];
static S_2_0: [u8; 1] = [97];
static S_2_1: [u8; 4] = [196, 133, 99, 97];
static S_2_2: [u8; 6] = [97, 106, 196, 133, 99, 97];
static S_2_3: [u8; 6] = [115, 122, 196, 133, 99, 97];
static S_2_4: [u8; 2] = [105, 97];
static S_2_5: [u8; 3] = [115, 122, 97];
static S_2_6: [u8; 6] = [105, 101, 106, 115, 122, 97];
static S_2_7: [u8; 4] = [97, 197, 130, 97];
static S_2_8: [u8; 5] = [105, 97, 197, 130, 97];
static S_2_9: [u8; 4] = [105, 197, 130, 97];
static S_2_10: [u8; 3] = [196, 133, 99];
static S_2_11: [u8; 5] = [97, 106, 196, 133, 99];
static S_2_12: [u8; 1] = [101];
static S_2_13: [u8; 4] = [196, 133, 99, 101];
static S_2_14: [u8; 6] = [97, 106, 196, 133, 99, 101];
static S_2_15: [u8; 6] = [115, 122, 196, 133, 99, 101];
static S_2_16: [u8; 2] = [105, 101];
static S_2_17: [u8; 3] = [99, 105, 101];
static S_2_18: [u8; 4] = [97, 99, 105, 101];
static S_2_19: [u8; 4] = [101, 99, 105, 101];
static S_2_20: [u8; 4] = [105, 99, 105, 101];
static S_2_21: [u8; 5] = [97, 106, 99, 105, 101];
static S_2_22: [u8; 7] = [108, 105, 197, 155, 99, 105, 101];
static S_2_23: [u8; 8] = [97, 108, 105, 197, 155, 99, 105, 101];
static S_2_24: [u8; 9] = [105, 101, 108, 105, 197, 155, 99, 105, 101];
static S_2_25: [u8; 8] = [105, 108, 105, 197, 155, 99, 105, 101];
static S_2_26: [u8; 8] = [197, 130, 121, 197, 155, 99, 105, 101];
static S_2_27: [u8; 9] = [97, 197, 130, 121, 197, 155, 99, 105, 101];
static S_2_28: [u8; 10] = [105, 97, 197, 130, 121, 197, 155, 99, 105, 101];
static S_2_29: [u8; 9] = [105, 197, 130, 121, 197, 155, 99, 105, 101];
static S_2_30: [u8; 3] = [115, 122, 101];
static S_2_31: [u8; 6] = [105, 101, 106, 115, 122, 101];
static S_2_32: [u8; 3] = [97, 99, 104];
static S_2_33: [u8; 4] = [105, 97, 99, 104];
static S_2_34: [u8; 3] = [105, 99, 104];
static S_2_35: [u8; 3] = [121, 99, 104];
static S_2_36: [u8; 1] = [105];
static S_2_37: [u8; 3] = [97, 108, 105];
static S_2_38: [u8; 4] = [105, 101, 108, 105];
static S_2_39: [u8; 3] = [105, 108, 105];
static S_2_40: [u8; 3] = [97, 109, 105];
static S_2_41: [u8; 4] = [105, 97, 109, 105];
static S_2_42: [u8; 3] = [105, 109, 105];
static S_2_43: [u8; 3] = [121, 109, 105];
static S_2_44: [u8; 3] = [111, 119, 105];
static S_2_45: [u8; 4] = [105, 111, 119, 105];
static S_2_46: [u8; 2] = [97, 106];
static S_2_47: [u8; 2] = [101, 106];
static S_2_48: [u8; 3] = [105, 101, 106];
static S_2_49: [u8; 2] = [97, 109];
static S_2_50: [u8; 5] = [97, 197, 130, 97, 109];
static S_2_51: [u8; 6] = [105, 97, 197, 130, 97, 109];
static S_2_52: [u8; 5] = [105, 197, 130, 97, 109];
static S_2_53: [u8; 2] = [101, 109];
static S_2_54: [u8; 3] = [105, 101, 109];
static S_2_55: [u8; 5] = [97, 197, 130, 101, 109];
static S_2_56: [u8; 6] = [105, 97, 197, 130, 101, 109];
static S_2_57: [u8; 5] = [105, 197, 130, 101, 109];
static S_2_58: [u8; 2] = [105, 109];
static S_2_59: [u8; 2] = [111, 109];
static S_2_60: [u8; 3] = [105, 111, 109];
static S_2_61: [u8; 2] = [121, 109];
static S_2_62: [u8; 1] = [111];
static S_2_63: [u8; 3] = [101, 103, 111];
static S_2_64: [u8; 4] = [105, 101, 103, 111];
static S_2_65: [u8; 4] = [97, 197, 130, 111];
static S_2_66: [u8; 5] = [105, 97, 197, 130, 111];
static S_2_67: [u8; 4] = [105, 197, 130, 111];
static S_2_68: [u8; 1] = [117];
static S_2_69: [u8; 2] = [105, 117];
static S_2_70: [u8; 3] = [101, 109, 117];
static S_2_71: [u8; 4] = [105, 101, 109, 117];
static S_2_72: [u8; 3] = [195, 179, 119];
static S_2_73: [u8; 1] = [121];
static S_2_74: [u8; 3] = [97, 109, 121];
static S_2_75: [u8; 3] = [101, 109, 121];
static S_2_76: [u8; 3] = [105, 109, 121];
static S_2_77: [u8; 6] = [108, 105, 197, 155, 109, 121];
static S_2_78: [u8; 7] = [97, 108, 105, 197, 155, 109, 121];
static S_2_79: [u8; 8] = [105, 101, 108, 105, 197, 155, 109, 121];
static S_2_80: [u8; 7] = [105, 108, 105, 197, 155, 109, 121];
static S_2_81: [u8; 7] = [197, 130, 121, 197, 155, 109, 121];
static S_2_82: [u8; 8] = [97, 197, 130, 121, 197, 155, 109, 121];
static S_2_83: [u8; 9] = [105, 97, 197, 130, 121, 197, 155, 109, 121];
static S_2_84: [u8; 8] = [105, 197, 130, 121, 197, 155, 109, 121];
static S_2_85: [u8; 4] = [97, 197, 130, 121];
static S_2_86: [u8; 5] = [105, 97, 197, 130, 121];
static S_2_87: [u8; 4] = [105, 197, 130, 121];
static S_2_88: [u8; 3] = [97, 115, 122];
static S_2_89: [u8; 3] = [101, 115, 122];
static S_2_90: [u8; 3] = [105, 115, 122];
static S_2_91: [u8; 3] = [97, 197, 130];
static S_2_92: [u8; 4] = [105, 97, 197, 130];
static S_2_93: [u8; 3] = [105, 197, 130];
static S_2_94: [u8; 2] = [196, 133];
static S_2_95: [u8; 5] = [196, 133, 99, 196, 133];
static S_2_96: [u8; 7] = [97, 106, 196, 133, 99, 196, 133];
static S_2_97: [u8; 7] = [115, 122, 196, 133, 99, 196, 133];
static S_2_98: [u8; 3] = [105, 196, 133];
static S_2_99: [u8; 4] = [97, 106, 196, 133];
static S_2_100: [u8; 4] = [115, 122, 196, 133];
static S_2_101: [u8; 7] = [105, 101, 106, 115, 122, 196, 133];
static S_2_102: [u8; 3] = [97, 196, 135];
static S_2_103: [u8; 4] = [105, 101, 196, 135];
static S_2_104: [u8; 3] = [105, 196, 135];
static S_2_105: [u8; 4] = [196, 133, 196, 135];
static S_2_106: [u8; 5] = [97, 197, 155, 196, 135];
static S_2_107: [u8; 5] = [101, 197, 155, 196, 135];
static S_2_108: [u8; 2] = [196, 153];
static S_2_109: [u8; 4] = [115, 122, 196, 153];
static S_2_110: [u8; 5] = [197, 130, 97, 197, 155];
static S_2_111: [u8; 6] = [97, 197, 130, 97, 197, 155];
static S_2_112: [u8; 7] = [105, 97, 197, 130, 97, 197, 155];
static S_2_113: [u8; 6] = [105, 197, 130, 97, 197, 155];
static S_2_114: [u8; 5] = [197, 130, 101, 197, 155];
static S_2_115: [u8; 6] = [97, 197, 130, 101, 197, 155];
static S_2_116: [u8; 7] = [105, 97, 197, 130, 101, 197, 155];
static S_2_117: [u8; 6] = [105, 197, 130, 101, 197, 155];
static S_3_0: [u8; 2] = [197, 132];
static S_3_1: [u8; 2] = [196, 135];
static S_3_2: [u8; 2] = [197, 155];
static S_3_3: [u8; 2] = [197, 186];
static G_V: [u8; 24] = [
    17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 16, 0, 0, 1,
];
static A_0: [Among; 5] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: 1,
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
        result: 1,
        function: 0,
    },
];
static A_1: [Among; 5] = [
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
        substring_i: -2,
        result: 2,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
];
static A_2: [Among; 118] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_1,
        substring_i: -1,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_4,
        substring_i: -4,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_5,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_6,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_7,
        substring_i: -7,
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
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_10,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_11,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_12,
        substring_i: 0,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_13,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_14,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_15,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_16,
        substring_i: -4,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_17,
        substring_i: -1,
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
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_20,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_21,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_22,
        substring_i: -5,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_23,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_24,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_25,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_26,
        substring_i: -9,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_27,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_28,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_29,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_30,
        substring_i: -18,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_31,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_32,
        substring_i: 0,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_33,
        substring_i: -1,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_34,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_35,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_36,
        substring_i: 0,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_37,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_38,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_39,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_40,
        substring_i: -4,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_41,
        substring_i: -1,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_42,
        substring_i: -6,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_43,
        substring_i: -7,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_44,
        substring_i: -8,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_45,
        substring_i: -1,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_46,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_47,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_48,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_49,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_50,
        substring_i: -1,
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
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_53,
        substring_i: 0,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_54,
        substring_i: -1,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_55,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_56,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_57,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_58,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_59,
        substring_i: 0,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_60,
        substring_i: -1,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_61,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_62,
        substring_i: 0,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_63,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_64,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_65,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_66,
        substring_i: -1,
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
        function: 1,
    },
    Among {
        s: &S_2_69,
        substring_i: -1,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_70,
        substring_i: -2,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_71,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_72,
        substring_i: 0,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_73,
        substring_i: 0,
        result: 5,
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
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_76,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_77,
        substring_i: -4,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_78,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_79,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_80,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_81,
        substring_i: -8,
        result: 4,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_84,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_85,
        substring_i: -12,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_86,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_87,
        substring_i: -14,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_88,
        substring_i: 0,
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
    Among {
        s: &S_2_91,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_92,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_93,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_94,
        substring_i: 0,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_95,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_96,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_97,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_98,
        substring_i: -4,
        result: 1,
        function: 1,
    },
    Among {
        s: &S_2_99,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_100,
        substring_i: -6,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_101,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_102,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_103,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_104,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_105,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_106,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_107,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_108,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_109,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_110,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_111,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_112,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_113,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_114,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_115,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_116,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_117,
        substring_i: -3,
        result: 1,
        function: 0,
    },
];
static A_3: [Among; 4] = [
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
    Among {
        s: &S_3_3,
        substring_i: 0,
        result: 4,
        function: 0,
    },
];

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.x.i_p1 = z.l;
    {
        ret = out_grouping_u(z, &G_V, 97, 281, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    {
        ret = in_grouping_u(z, &G_V, 97, 281, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    z.x.i_p1 = z.c;
    return 1;
}

fn r_R1(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= z.c) as i32);
}

fn r_remove_endings(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    {
        v_1 = (z.l - z.c);
        'lab0: {
            {
                if (z.c < z.x.i_p1) {
                    break 'lab0;
                }
                v_2 = z.lb;
                z.lb = z.x.i_p1;
                z.ket = z.c;
                if !(find_among_b(z, &A_0, None) != 0) {
                    z.lb = v_2;
                    break 'lab0;
                }
                z.bra = z.c;
                z.lb = v_2;
            }
            {
                ret = slice_del(z);
                if (ret < 0) {
                    return ret;
                }
            }
        }
        z.c = (z.l - v_1);
    }
    z.ket = z.c;
    among_var = find_among_b(z, &A_2, Some(r_R1 as Call));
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
                    ret = slice_from_s(z, 1, &S_0);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                'l2: loop {
                    v_3 = (z.l - z.c);
                    'lab1: {
                        {
                            v_4 = (z.l - z.c);
                            {
                                ret = r_R1(z);
                                if (ret == 0) {
                                    break 'lab1;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.c = (z.l - v_4);
                            {
                                ret = slice_del(z);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_3);
                    {
                        ret = slice_from_s(z, 1, &S_1);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 2, &S_2);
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
                {
                    v_5 = (z.l - z.c);
                    z.ket = z.c;
                    'lab2: {
                        if (((z.c - 1) <= z.lb)
                            || (((z.p[(z.c - 1) as usize] as i32) != 99)
                                && ((z.p[(z.c - 1) as usize] as i32) != 122)))
                        {
                            z.c = (z.l - v_5);
                            break 'lab2;
                        }
                        among_var = find_among_b(z, &A_1, None);
                        if !(among_var != 0) {
                            z.c = (z.l - v_5);
                            break 'lab2;
                        }
                        z.bra = z.c;
                        'l3: {
                            match among_var {
                                1 => {
                                    {
                                        ret = slice_del(z);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                2 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_3);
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
            _ => {}
        }
    }
    return 1;
}

fn r_normalize_consonant(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    among_var = find_among_b(z, &A_3, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'lab0: {
        if (z.c > z.lb) {
            break 'lab0;
        }
        return 0;
    }
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 1, &S_4);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 1, &S_5);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 1, &S_6);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 1, &S_7);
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
    'l1: loop {
        v_2 = z.c;
        'lab0: {
            {
                ret = skip_utf8(&z.p, z.c, z.l, 2);
                if (ret < 0) {
                    break 'lab0;
                }
                z.c = ret;
            }
            z.lb = z.c;
            z.c = z.l;
            {
                ret = r_remove_endings(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = z.lb;
            break 'l1;
        }
        z.c = v_2;
        z.lb = z.c;
        z.c = z.l;
        {
            ret = r_normalize_consonant(z);
            if (ret <= 0) {
                return ret;
            }
        }
        z.c = z.lb;
        break 'l1;
    }
    return 1;
}
