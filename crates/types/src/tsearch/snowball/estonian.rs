//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_estonian.c`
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
static S_1: [u8; 4] = [108, 97, 115, 101];
static S_2: [u8; 4] = [109, 105, 115, 101];
static S_3: [u8; 4] = [108, 105, 115, 101];
static S_4: [u8; 3] = [105, 107, 117];
static S_5: [u8; 1] = [101];
static S_6: [u8; 1] = [116];
static S_7: [u8; 1] = [107];
static S_8: [u8; 1] = [112];
static S_9: [u8; 1] = [116];
static S_10: [u8; 3] = [106, 111, 111];
static S_11: [u8; 3] = [115, 97, 97];
static S_12: [u8; 5] = [118, 105, 105, 109, 97];
static S_13: [u8; 5] = [107, 101, 101, 115, 105];
static S_14: [u8; 5] = [108, 195, 182, 195, 182];
static S_15: [u8; 4] = [108, 195, 181, 105];
static S_16: [u8; 3] = [108, 111, 111];
static S_17: [u8; 6] = [107, 195, 164, 105, 115, 105];
static S_18: [u8; 5] = [115, 195, 182, 195, 182];
static S_19: [u8; 3] = [116, 111, 111];
static S_20: [u8; 6] = [118, 195, 181, 105, 115, 105];
static S_21: [u8; 7] = [106, 195, 164, 195, 164, 109, 97];
static S_22: [u8; 7] = [109, 195, 188, 195, 188, 115, 105];
static S_23: [u8; 4] = [108, 117, 103, 101];
static S_24: [u8; 5] = [112, 195, 181, 100, 101];
static S_25: [u8; 4] = [108, 97, 100, 117];
static S_26: [u8; 4] = [116, 101, 103, 105];
static S_27: [u8; 5] = [110, 195, 164, 103, 105];
static S_0_0: [u8; 2] = [103, 105];
static S_0_1: [u8; 2] = [107, 105];
static S_1_0: [u8; 2] = [100, 97];
static S_1_1: [u8; 4] = [109, 97, 116, 97];
static S_1_2: [u8; 1] = [98];
static S_1_3: [u8; 4] = [107, 115, 105, 100];
static S_1_4: [u8; 6] = [110, 117, 107, 115, 105, 100];
static S_1_5: [u8; 2] = [109, 101];
static S_1_6: [u8; 4] = [115, 105, 109, 101];
static S_1_7: [u8; 5] = [107, 115, 105, 109, 101];
static S_1_8: [u8; 7] = [110, 117, 107, 115, 105, 109, 101];
static S_1_9: [u8; 4] = [97, 107, 115, 101];
static S_1_10: [u8; 5] = [100, 97, 107, 115, 101];
static S_1_11: [u8; 5] = [116, 97, 107, 115, 101];
static S_1_12: [u8; 4] = [115, 105, 116, 101];
static S_1_13: [u8; 5] = [107, 115, 105, 116, 101];
static S_1_14: [u8; 7] = [110, 117, 107, 115, 105, 116, 101];
static S_1_15: [u8; 1] = [110];
static S_1_16: [u8; 3] = [115, 105, 110];
static S_1_17: [u8; 4] = [107, 115, 105, 110];
static S_1_18: [u8; 6] = [110, 117, 107, 115, 105, 110];
static S_1_19: [u8; 4] = [100, 97, 107, 115];
static S_1_20: [u8; 4] = [116, 97, 107, 115];
static S_2_0: [u8; 2] = [97, 97];
static S_2_1: [u8; 2] = [101, 101];
static S_2_2: [u8; 2] = [105, 105];
static S_2_3: [u8; 2] = [111, 111];
static S_2_4: [u8; 2] = [117, 117];
static S_2_5: [u8; 4] = [195, 164, 195, 164];
static S_2_6: [u8; 4] = [195, 181, 195, 181];
static S_2_7: [u8; 4] = [195, 182, 195, 182];
static S_2_8: [u8; 4] = [195, 188, 195, 188];
static S_3_0: [u8; 4] = [108, 97, 110, 101];
static S_3_1: [u8; 4] = [108, 105, 110, 101];
static S_3_2: [u8; 4] = [109, 105, 110, 101];
static S_3_3: [u8; 5] = [108, 97, 115, 115, 101];
static S_3_4: [u8; 5] = [108, 105, 115, 115, 101];
static S_3_5: [u8; 5] = [109, 105, 115, 115, 101];
static S_3_6: [u8; 4] = [108, 97, 115, 105];
static S_3_7: [u8; 4] = [108, 105, 115, 105];
static S_3_8: [u8; 4] = [109, 105, 115, 105];
static S_3_9: [u8; 4] = [108, 97, 115, 116];
static S_3_10: [u8; 4] = [108, 105, 115, 116];
static S_3_11: [u8; 4] = [109, 105, 115, 116];
static S_4_0: [u8; 2] = [103, 97];
static S_4_1: [u8; 2] = [116, 97];
static S_4_2: [u8; 2] = [108, 101];
static S_4_3: [u8; 3] = [115, 115, 101];
static S_4_4: [u8; 1] = [108];
static S_4_5: [u8; 1] = [115];
static S_4_6: [u8; 2] = [107, 115];
static S_4_7: [u8; 1] = [116];
static S_4_8: [u8; 2] = [108, 116];
static S_4_9: [u8; 2] = [115, 116];
static S_5_1: [u8; 3] = [108, 97, 115];
static S_5_2: [u8; 3] = [108, 105, 115];
static S_5_3: [u8; 3] = [109, 105, 115];
static S_5_4: [u8; 1] = [116];
static S_6_0: [u8; 1] = [100];
static S_6_1: [u8; 3] = [115, 105, 100];
static S_6_2: [u8; 2] = [100, 101];
static S_6_3: [u8; 6] = [105, 107, 107, 117, 100, 101];
static S_6_4: [u8; 3] = [105, 107, 101];
static S_6_5: [u8; 4] = [105, 107, 107, 101];
static S_6_6: [u8; 2] = [116, 101];
static S_7_0: [u8; 2] = [118, 97];
static S_7_1: [u8; 2] = [100, 117];
static S_7_2: [u8; 2] = [110, 117];
static S_7_3: [u8; 2] = [116, 117];
static S_8_0: [u8; 2] = [107, 107];
static S_8_1: [u8; 2] = [112, 112];
static S_8_2: [u8; 2] = [116, 116];
static S_9_0: [u8; 2] = [109, 97];
static S_9_1: [u8; 3] = [109, 97, 105];
static S_9_2: [u8; 1] = [109];
static S_10_0: [u8; 4] = [106, 111, 111, 98];
static S_10_1: [u8; 4] = [106, 111, 111, 100];
static S_10_2: [u8; 8] = [106, 111, 111, 100, 97, 107, 115, 101];
static S_10_3: [u8; 5] = [106, 111, 111, 109, 97];
static S_10_4: [u8; 7] = [106, 111, 111, 109, 97, 116, 97];
static S_10_5: [u8; 5] = [106, 111, 111, 109, 101];
static S_10_6: [u8; 4] = [106, 111, 111, 110];
static S_10_7: [u8; 5] = [106, 111, 111, 116, 101];
static S_10_8: [u8; 6] = [106, 111, 111, 118, 97, 100];
static S_10_9: [u8; 4] = [106, 117, 117, 97];
static S_10_10: [u8; 7] = [106, 117, 117, 97, 107, 115, 101];
static S_10_11: [u8; 4] = [106, 195, 164, 105];
static S_10_12: [u8; 5] = [106, 195, 164, 105, 100];
static S_10_13: [u8; 6] = [106, 195, 164, 105, 109, 101];
static S_10_14: [u8; 5] = [106, 195, 164, 105, 110];
static S_10_15: [u8; 6] = [106, 195, 164, 105, 116, 101];
static S_10_16: [u8; 6] = [106, 195, 164, 195, 164, 98];
static S_10_17: [u8; 6] = [106, 195, 164, 195, 164, 100];
static S_10_18: [u8; 7] = [106, 195, 164, 195, 164, 100, 97];
static S_10_19: [u8; 10] = [106, 195, 164, 195, 164, 100, 97, 107, 115, 101];
static S_10_20: [u8; 7] = [106, 195, 164, 195, 164, 100, 105];
static S_10_21: [u8; 7] = [106, 195, 164, 195, 164, 107, 115];
static S_10_22: [u8; 9] = [106, 195, 164, 195, 164, 107, 115, 105, 100];
static S_10_23: [u8; 10] = [106, 195, 164, 195, 164, 107, 115, 105, 109, 101];
static S_10_24: [u8; 9] = [106, 195, 164, 195, 164, 107, 115, 105, 110];
static S_10_25: [u8; 10] = [106, 195, 164, 195, 164, 107, 115, 105, 116, 101];
static S_10_26: [u8; 7] = [106, 195, 164, 195, 164, 109, 97];
static S_10_27: [u8; 9] = [106, 195, 164, 195, 164, 109, 97, 116, 97];
static S_10_28: [u8; 7] = [106, 195, 164, 195, 164, 109, 101];
static S_10_29: [u8; 6] = [106, 195, 164, 195, 164, 110];
static S_10_30: [u8; 7] = [106, 195, 164, 195, 164, 116, 101];
static S_10_31: [u8; 8] = [106, 195, 164, 195, 164, 118, 97, 100];
static S_10_32: [u8; 4] = [106, 195, 181, 105];
static S_10_33: [u8; 5] = [106, 195, 181, 105, 100];
static S_10_34: [u8; 6] = [106, 195, 181, 105, 109, 101];
static S_10_35: [u8; 5] = [106, 195, 181, 105, 110];
static S_10_36: [u8; 6] = [106, 195, 181, 105, 116, 101];
static S_10_37: [u8; 4] = [107, 101, 101, 98];
static S_10_38: [u8; 4] = [107, 101, 101, 100];
static S_10_39: [u8; 8] = [107, 101, 101, 100, 97, 107, 115, 101];
static S_10_40: [u8; 5] = [107, 101, 101, 107, 115];
static S_10_41: [u8; 7] = [107, 101, 101, 107, 115, 105, 100];
static S_10_42: [u8; 8] = [107, 101, 101, 107, 115, 105, 109, 101];
static S_10_43: [u8; 7] = [107, 101, 101, 107, 115, 105, 110];
static S_10_44: [u8; 8] = [107, 101, 101, 107, 115, 105, 116, 101];
static S_10_45: [u8; 5] = [107, 101, 101, 109, 97];
static S_10_46: [u8; 7] = [107, 101, 101, 109, 97, 116, 97];
static S_10_47: [u8; 5] = [107, 101, 101, 109, 101];
static S_10_48: [u8; 4] = [107, 101, 101, 110];
static S_10_49: [u8; 4] = [107, 101, 101, 115];
static S_10_50: [u8; 5] = [107, 101, 101, 116, 97];
static S_10_51: [u8; 5] = [107, 101, 101, 116, 101];
static S_10_52: [u8; 6] = [107, 101, 101, 118, 97, 100];
static S_10_53: [u8; 5] = [107, 195, 164, 105, 97];
static S_10_54: [u8; 8] = [107, 195, 164, 105, 97, 107, 115, 101];
static S_10_55: [u8; 5] = [107, 195, 164, 105, 98];
static S_10_56: [u8; 5] = [107, 195, 164, 105, 100];
static S_10_57: [u8; 6] = [107, 195, 164, 105, 100, 105];
static S_10_58: [u8; 6] = [107, 195, 164, 105, 107, 115];
static S_10_59: [u8; 8] = [107, 195, 164, 105, 107, 115, 105, 100];
static S_10_60: [u8; 9] = [107, 195, 164, 105, 107, 115, 105, 109, 101];
static S_10_61: [u8; 8] = [107, 195, 164, 105, 107, 115, 105, 110];
static S_10_62: [u8; 9] = [107, 195, 164, 105, 107, 115, 105, 116, 101];
static S_10_63: [u8; 6] = [107, 195, 164, 105, 109, 97];
static S_10_64: [u8; 8] = [107, 195, 164, 105, 109, 97, 116, 97];
static S_10_65: [u8; 6] = [107, 195, 164, 105, 109, 101];
static S_10_66: [u8; 5] = [107, 195, 164, 105, 110];
static S_10_67: [u8; 5] = [107, 195, 164, 105, 115];
static S_10_68: [u8; 6] = [107, 195, 164, 105, 116, 101];
static S_10_69: [u8; 7] = [107, 195, 164, 105, 118, 97, 100];
static S_10_70: [u8; 4] = [108, 97, 111, 98];
static S_10_71: [u8; 4] = [108, 97, 111, 100];
static S_10_72: [u8; 5] = [108, 97, 111, 107, 115];
static S_10_73: [u8; 7] = [108, 97, 111, 107, 115, 105, 100];
static S_10_74: [u8; 8] = [108, 97, 111, 107, 115, 105, 109, 101];
static S_10_75: [u8; 7] = [108, 97, 111, 107, 115, 105, 110];
static S_10_76: [u8; 8] = [108, 97, 111, 107, 115, 105, 116, 101];
static S_10_77: [u8; 5] = [108, 97, 111, 109, 101];
static S_10_78: [u8; 4] = [108, 97, 111, 110];
static S_10_79: [u8; 5] = [108, 97, 111, 116, 101];
static S_10_80: [u8; 6] = [108, 97, 111, 118, 97, 100];
static S_10_81: [u8; 4] = [108, 111, 101, 98];
static S_10_82: [u8; 4] = [108, 111, 101, 100];
static S_10_83: [u8; 5] = [108, 111, 101, 107, 115];
static S_10_84: [u8; 7] = [108, 111, 101, 107, 115, 105, 100];
static S_10_85: [u8; 8] = [108, 111, 101, 107, 115, 105, 109, 101];
static S_10_86: [u8; 7] = [108, 111, 101, 107, 115, 105, 110];
static S_10_87: [u8; 8] = [108, 111, 101, 107, 115, 105, 116, 101];
static S_10_88: [u8; 5] = [108, 111, 101, 109, 101];
static S_10_89: [u8; 4] = [108, 111, 101, 110];
static S_10_90: [u8; 5] = [108, 111, 101, 116, 101];
static S_10_91: [u8; 6] = [108, 111, 101, 118, 97, 100];
static S_10_92: [u8; 4] = [108, 111, 111, 98];
static S_10_93: [u8; 4] = [108, 111, 111, 100];
static S_10_94: [u8; 5] = [108, 111, 111, 100, 105];
static S_10_95: [u8; 5] = [108, 111, 111, 107, 115];
static S_10_96: [u8; 7] = [108, 111, 111, 107, 115, 105, 100];
static S_10_97: [u8; 8] = [108, 111, 111, 107, 115, 105, 109, 101];
static S_10_98: [u8; 7] = [108, 111, 111, 107, 115, 105, 110];
static S_10_99: [u8; 8] = [108, 111, 111, 107, 115, 105, 116, 101];
static S_10_100: [u8; 5] = [108, 111, 111, 109, 97];
static S_10_101: [u8; 7] = [108, 111, 111, 109, 97, 116, 97];
static S_10_102: [u8; 5] = [108, 111, 111, 109, 101];
static S_10_103: [u8; 4] = [108, 111, 111, 110];
static S_10_104: [u8; 5] = [108, 111, 111, 116, 101];
static S_10_105: [u8; 6] = [108, 111, 111, 118, 97, 100];
static S_10_106: [u8; 4] = [108, 117, 117, 97];
static S_10_107: [u8; 7] = [108, 117, 117, 97, 107, 115, 101];
static S_10_108: [u8; 4] = [108, 195, 181, 105];
static S_10_109: [u8; 5] = [108, 195, 181, 105, 100];
static S_10_110: [u8; 6] = [108, 195, 181, 105, 109, 101];
static S_10_111: [u8; 5] = [108, 195, 181, 105, 110];
static S_10_112: [u8; 6] = [108, 195, 181, 105, 116, 101];
static S_10_113: [u8; 6] = [108, 195, 182, 195, 182, 98];
static S_10_114: [u8; 6] = [108, 195, 182, 195, 182, 100];
static S_10_115: [u8; 10] = [108, 195, 182, 195, 182, 100, 97, 107, 115, 101];
static S_10_116: [u8; 7] = [108, 195, 182, 195, 182, 100, 105];
static S_10_117: [u8; 7] = [108, 195, 182, 195, 182, 107, 115];
static S_10_118: [u8; 9] = [108, 195, 182, 195, 182, 107, 115, 105, 100];
static S_10_119: [u8; 10] = [108, 195, 182, 195, 182, 107, 115, 105, 109, 101];
static S_10_120: [u8; 9] = [108, 195, 182, 195, 182, 107, 115, 105, 110];
static S_10_121: [u8; 10] = [108, 195, 182, 195, 182, 107, 115, 105, 116, 101];
static S_10_122: [u8; 7] = [108, 195, 182, 195, 182, 109, 97];
static S_10_123: [u8; 9] = [108, 195, 182, 195, 182, 109, 97, 116, 97];
static S_10_124: [u8; 7] = [108, 195, 182, 195, 182, 109, 101];
static S_10_125: [u8; 6] = [108, 195, 182, 195, 182, 110];
static S_10_126: [u8; 7] = [108, 195, 182, 195, 182, 116, 101];
static S_10_127: [u8; 8] = [108, 195, 182, 195, 182, 118, 97, 100];
static S_10_128: [u8; 6] = [108, 195, 188, 195, 188, 97];
static S_10_129: [u8; 9] = [108, 195, 188, 195, 188, 97, 107, 115, 101];
static S_10_130: [u8; 6] = [109, 195, 188, 195, 188, 97];
static S_10_131: [u8; 9] = [109, 195, 188, 195, 188, 97, 107, 115, 101];
static S_10_132: [u8; 6] = [109, 195, 188, 195, 188, 98];
static S_10_133: [u8; 6] = [109, 195, 188, 195, 188, 100];
static S_10_134: [u8; 7] = [109, 195, 188, 195, 188, 100, 105];
static S_10_135: [u8; 7] = [109, 195, 188, 195, 188, 107, 115];
static S_10_136: [u8; 9] = [109, 195, 188, 195, 188, 107, 115, 105, 100];
static S_10_137: [u8; 10] = [109, 195, 188, 195, 188, 107, 115, 105, 109, 101];
static S_10_138: [u8; 9] = [109, 195, 188, 195, 188, 107, 115, 105, 110];
static S_10_139: [u8; 10] = [109, 195, 188, 195, 188, 107, 115, 105, 116, 101];
static S_10_140: [u8; 7] = [109, 195, 188, 195, 188, 109, 97];
static S_10_141: [u8; 9] = [109, 195, 188, 195, 188, 109, 97, 116, 97];
static S_10_142: [u8; 7] = [109, 195, 188, 195, 188, 109, 101];
static S_10_143: [u8; 6] = [109, 195, 188, 195, 188, 110];
static S_10_144: [u8; 6] = [109, 195, 188, 195, 188, 115];
static S_10_145: [u8; 7] = [109, 195, 188, 195, 188, 116, 101];
static S_10_146: [u8; 8] = [109, 195, 188, 195, 188, 118, 97, 100];
static S_10_147: [u8; 5] = [110, 195, 164, 101, 98];
static S_10_148: [u8; 5] = [110, 195, 164, 101, 100];
static S_10_149: [u8; 6] = [110, 195, 164, 101, 107, 115];
static S_10_150: [u8; 8] = [110, 195, 164, 101, 107, 115, 105, 100];
static S_10_151: [u8; 9] = [110, 195, 164, 101, 107, 115, 105, 109, 101];
static S_10_152: [u8; 8] = [110, 195, 164, 101, 107, 115, 105, 110];
static S_10_153: [u8; 9] = [110, 195, 164, 101, 107, 115, 105, 116, 101];
static S_10_154: [u8; 6] = [110, 195, 164, 101, 109, 101];
static S_10_155: [u8; 5] = [110, 195, 164, 101, 110];
static S_10_156: [u8; 6] = [110, 195, 164, 101, 116, 101];
static S_10_157: [u8; 7] = [110, 195, 164, 101, 118, 97, 100];
static S_10_158: [u8; 7] = [110, 195, 164, 103, 101, 109, 97];
static S_10_159: [u8; 9] = [110, 195, 164, 103, 101, 109, 97, 116, 97];
static S_10_160: [u8; 5] = [110, 195, 164, 104, 97];
static S_10_161: [u8; 8] = [110, 195, 164, 104, 97, 107, 115, 101];
static S_10_162: [u8; 6] = [110, 195, 164, 104, 116, 105];
static S_10_163: [u8; 5] = [112, 195, 181, 101, 98];
static S_10_164: [u8; 5] = [112, 195, 181, 101, 100];
static S_10_165: [u8; 6] = [112, 195, 181, 101, 107, 115];
static S_10_166: [u8; 8] = [112, 195, 181, 101, 107, 115, 105, 100];
static S_10_167: [u8; 9] = [112, 195, 181, 101, 107, 115, 105, 109, 101];
static S_10_168: [u8; 8] = [112, 195, 181, 101, 107, 115, 105, 110];
static S_10_169: [u8; 9] = [112, 195, 181, 101, 107, 115, 105, 116, 101];
static S_10_170: [u8; 6] = [112, 195, 181, 101, 109, 101];
static S_10_171: [u8; 5] = [112, 195, 181, 101, 110];
static S_10_172: [u8; 6] = [112, 195, 181, 101, 116, 101];
static S_10_173: [u8; 7] = [112, 195, 181, 101, 118, 97, 100];
static S_10_174: [u8; 4] = [115, 97, 97, 98];
static S_10_175: [u8; 4] = [115, 97, 97, 100];
static S_10_176: [u8; 5] = [115, 97, 97, 100, 97];
static S_10_177: [u8; 8] = [115, 97, 97, 100, 97, 107, 115, 101];
static S_10_178: [u8; 5] = [115, 97, 97, 100, 105];
static S_10_179: [u8; 5] = [115, 97, 97, 107, 115];
static S_10_180: [u8; 7] = [115, 97, 97, 107, 115, 105, 100];
static S_10_181: [u8; 8] = [115, 97, 97, 107, 115, 105, 109, 101];
static S_10_182: [u8; 7] = [115, 97, 97, 107, 115, 105, 110];
static S_10_183: [u8; 8] = [115, 97, 97, 107, 115, 105, 116, 101];
static S_10_184: [u8; 5] = [115, 97, 97, 109, 97];
static S_10_185: [u8; 7] = [115, 97, 97, 109, 97, 116, 97];
static S_10_186: [u8; 5] = [115, 97, 97, 109, 101];
static S_10_187: [u8; 4] = [115, 97, 97, 110];
static S_10_188: [u8; 5] = [115, 97, 97, 116, 101];
static S_10_189: [u8; 6] = [115, 97, 97, 118, 97, 100];
static S_10_190: [u8; 3] = [115, 97, 105];
static S_10_191: [u8; 4] = [115, 97, 105, 100];
static S_10_192: [u8; 5] = [115, 97, 105, 109, 101];
static S_10_193: [u8; 4] = [115, 97, 105, 110];
static S_10_194: [u8; 5] = [115, 97, 105, 116, 101];
static S_10_195: [u8; 4] = [115, 195, 181, 105];
static S_10_196: [u8; 5] = [115, 195, 181, 105, 100];
static S_10_197: [u8; 6] = [115, 195, 181, 105, 109, 101];
static S_10_198: [u8; 5] = [115, 195, 181, 105, 110];
static S_10_199: [u8; 6] = [115, 195, 181, 105, 116, 101];
static S_10_200: [u8; 6] = [115, 195, 182, 195, 182, 98];
static S_10_201: [u8; 6] = [115, 195, 182, 195, 182, 100];
static S_10_202: [u8; 10] = [115, 195, 182, 195, 182, 100, 97, 107, 115, 101];
static S_10_203: [u8; 7] = [115, 195, 182, 195, 182, 100, 105];
static S_10_204: [u8; 7] = [115, 195, 182, 195, 182, 107, 115];
static S_10_205: [u8; 9] = [115, 195, 182, 195, 182, 107, 115, 105, 100];
static S_10_206: [u8; 10] = [115, 195, 182, 195, 182, 107, 115, 105, 109, 101];
static S_10_207: [u8; 9] = [115, 195, 182, 195, 182, 107, 115, 105, 110];
static S_10_208: [u8; 10] = [115, 195, 182, 195, 182, 107, 115, 105, 116, 101];
static S_10_209: [u8; 7] = [115, 195, 182, 195, 182, 109, 97];
static S_10_210: [u8; 9] = [115, 195, 182, 195, 182, 109, 97, 116, 97];
static S_10_211: [u8; 7] = [115, 195, 182, 195, 182, 109, 101];
static S_10_212: [u8; 6] = [115, 195, 182, 195, 182, 110];
static S_10_213: [u8; 7] = [115, 195, 182, 195, 182, 116, 101];
static S_10_214: [u8; 8] = [115, 195, 182, 195, 182, 118, 97, 100];
static S_10_215: [u8; 6] = [115, 195, 188, 195, 188, 97];
static S_10_216: [u8; 9] = [115, 195, 188, 195, 188, 97, 107, 115, 101];
static S_10_217: [u8; 4] = [116, 101, 101, 98];
static S_10_218: [u8; 4] = [116, 101, 101, 100];
static S_10_219: [u8; 5] = [116, 101, 101, 107, 115];
static S_10_220: [u8; 7] = [116, 101, 101, 107, 115, 105, 100];
static S_10_221: [u8; 8] = [116, 101, 101, 107, 115, 105, 109, 101];
static S_10_222: [u8; 7] = [116, 101, 101, 107, 115, 105, 110];
static S_10_223: [u8; 8] = [116, 101, 101, 107, 115, 105, 116, 101];
static S_10_224: [u8; 5] = [116, 101, 101, 109, 101];
static S_10_225: [u8; 4] = [116, 101, 101, 110];
static S_10_226: [u8; 5] = [116, 101, 101, 116, 101];
static S_10_227: [u8; 6] = [116, 101, 101, 118, 97, 100];
static S_10_228: [u8; 6] = [116, 101, 103, 101, 109, 97];
static S_10_229: [u8; 8] = [116, 101, 103, 101, 109, 97, 116, 97];
static S_10_230: [u8; 4] = [116, 101, 104, 97];
static S_10_231: [u8; 7] = [116, 101, 104, 97, 107, 115, 101];
static S_10_232: [u8; 5] = [116, 101, 104, 116, 105];
static S_10_233: [u8; 4] = [116, 111, 111, 98];
static S_10_234: [u8; 4] = [116, 111, 111, 100];
static S_10_235: [u8; 5] = [116, 111, 111, 100, 105];
static S_10_236: [u8; 5] = [116, 111, 111, 107, 115];
static S_10_237: [u8; 7] = [116, 111, 111, 107, 115, 105, 100];
static S_10_238: [u8; 8] = [116, 111, 111, 107, 115, 105, 109, 101];
static S_10_239: [u8; 7] = [116, 111, 111, 107, 115, 105, 110];
static S_10_240: [u8; 8] = [116, 111, 111, 107, 115, 105, 116, 101];
static S_10_241: [u8; 5] = [116, 111, 111, 109, 97];
static S_10_242: [u8; 7] = [116, 111, 111, 109, 97, 116, 97];
static S_10_243: [u8; 5] = [116, 111, 111, 109, 101];
static S_10_244: [u8; 4] = [116, 111, 111, 110];
static S_10_245: [u8; 5] = [116, 111, 111, 116, 101];
static S_10_246: [u8; 6] = [116, 111, 111, 118, 97, 100];
static S_10_247: [u8; 4] = [116, 117, 117, 97];
static S_10_248: [u8; 7] = [116, 117, 117, 97, 107, 115, 101];
static S_10_249: [u8; 4] = [116, 195, 181, 105];
static S_10_250: [u8; 5] = [116, 195, 181, 105, 100];
static S_10_251: [u8; 6] = [116, 195, 181, 105, 109, 101];
static S_10_252: [u8; 5] = [116, 195, 181, 105, 110];
static S_10_253: [u8; 6] = [116, 195, 181, 105, 116, 101];
static S_10_254: [u8; 4] = [118, 105, 105, 97];
static S_10_255: [u8; 7] = [118, 105, 105, 97, 107, 115, 101];
static S_10_256: [u8; 4] = [118, 105, 105, 98];
static S_10_257: [u8; 4] = [118, 105, 105, 100];
static S_10_258: [u8; 5] = [118, 105, 105, 100, 105];
static S_10_259: [u8; 5] = [118, 105, 105, 107, 115];
static S_10_260: [u8; 7] = [118, 105, 105, 107, 115, 105, 100];
static S_10_261: [u8; 8] = [118, 105, 105, 107, 115, 105, 109, 101];
static S_10_262: [u8; 7] = [118, 105, 105, 107, 115, 105, 110];
static S_10_263: [u8; 8] = [118, 105, 105, 107, 115, 105, 116, 101];
static S_10_264: [u8; 5] = [118, 105, 105, 109, 97];
static S_10_265: [u8; 7] = [118, 105, 105, 109, 97, 116, 97];
static S_10_266: [u8; 5] = [118, 105, 105, 109, 101];
static S_10_267: [u8; 4] = [118, 105, 105, 110];
static S_10_268: [u8; 7] = [118, 105, 105, 115, 105, 109, 101];
static S_10_269: [u8; 6] = [118, 105, 105, 115, 105, 110];
static S_10_270: [u8; 7] = [118, 105, 105, 115, 105, 116, 101];
static S_10_271: [u8; 5] = [118, 105, 105, 116, 101];
static S_10_272: [u8; 6] = [118, 105, 105, 118, 97, 100];
static S_10_273: [u8; 5] = [118, 195, 181, 105, 98];
static S_10_274: [u8; 5] = [118, 195, 181, 105, 100];
static S_10_275: [u8; 6] = [118, 195, 181, 105, 100, 97];
static S_10_276: [u8; 9] = [118, 195, 181, 105, 100, 97, 107, 115, 101];
static S_10_277: [u8; 6] = [118, 195, 181, 105, 100, 105];
static S_10_278: [u8; 6] = [118, 195, 181, 105, 107, 115];
static S_10_279: [u8; 8] = [118, 195, 181, 105, 107, 115, 105, 100];
static S_10_280: [u8; 9] = [118, 195, 181, 105, 107, 115, 105, 109, 101];
static S_10_281: [u8; 8] = [118, 195, 181, 105, 107, 115, 105, 110];
static S_10_282: [u8; 9] = [118, 195, 181, 105, 107, 115, 105, 116, 101];
static S_10_283: [u8; 6] = [118, 195, 181, 105, 109, 97];
static S_10_284: [u8; 8] = [118, 195, 181, 105, 109, 97, 116, 97];
static S_10_285: [u8; 6] = [118, 195, 181, 105, 109, 101];
static S_10_286: [u8; 5] = [118, 195, 181, 105, 110];
static S_10_287: [u8; 5] = [118, 195, 181, 105, 115];
static S_10_288: [u8; 6] = [118, 195, 181, 105, 116, 101];
static S_10_289: [u8; 7] = [118, 195, 181, 105, 118, 97, 100];
static G_V1: [u8; 20] = [
    17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 48, 8,
];
static G_RV: [u8; 3] = [17, 65, 16];
static G_KI: [u8; 36] = [
    117, 66, 6, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    128, 0, 0, 0, 16,
];
static G_GI: [u8; 20] = [
    21, 123, 243, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 48, 8,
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
static A_1: [Among; 21] = [
    Among {
        s: &S_1_0,
        substring_i: 0,
        result: 3,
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
        result: 3,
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
    Among {
        s: &S_1_5,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_1_6,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_7,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_8,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_9,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_10,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_11,
        substring_i: -2,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_14,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_15,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_1_16,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_17,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_18,
        substring_i: -1,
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
];
static A_2: [Among; 9] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_4,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_5,
        substring_i: 0,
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
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_2_8,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_3: [Among; 12] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: 0,
        result: 3,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_5,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_6,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_7,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_8,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: 0,
        result: 1,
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
];
static A_4: [Among; 10] = [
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_7,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_4_8,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_4_9,
        substring_i: -2,
        result: 1,
        function: 0,
    },
];
static A_5: [Among; 5] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 2,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_3,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_5_4,
        substring_i: -4,
        result: -1,
        function: 0,
    },
];
static A_6: [Among; 7] = [
    Among {
        s: &S_6_0,
        substring_i: 0,
        result: 4,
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
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_6_3,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_4,
        substring_i: 0,
        result: 1,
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
        result: 3,
        function: 0,
    },
];
static A_7: [Among; 4] = [
    Among {
        s: &S_7_0,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_1,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_2,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_7_3,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_8: [Among; 3] = [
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
    Among {
        s: &S_8_2,
        substring_i: 0,
        result: 3,
        function: 0,
    },
];
static A_9: [Among; 3] = [
    Among {
        s: &S_9_0,
        substring_i: 0,
        result: 2,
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
];
static A_10: [Among; 290] = [
    Among {
        s: &S_10_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_1,
        substring_i: 0,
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
        substring_i: 0,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_6,
        substring_i: 0,
        result: 1,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_10,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_11,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_12,
        substring_i: -1,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_13,
        substring_i: -2,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_14,
        substring_i: -3,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_15,
        substring_i: -4,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_16,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_17,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_18,
        substring_i: -1,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_19,
        substring_i: -1,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_20,
        substring_i: -3,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_21,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_22,
        substring_i: -1,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_23,
        substring_i: -2,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_24,
        substring_i: -3,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_25,
        substring_i: -4,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_26,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_27,
        substring_i: -1,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_28,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_29,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_30,
        substring_i: 0,
        result: 12,
        function: 0,
    },
    Among {
        s: &S_10_31,
        substring_i: 0,
        result: 12,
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
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_35,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_36,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_10_37,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_38,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_39,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_40,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_41,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_42,
        substring_i: -2,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_43,
        substring_i: -3,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_44,
        substring_i: -4,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_45,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_46,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_47,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_48,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_49,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_50,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_51,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_52,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_10_53,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_54,
        substring_i: -1,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_55,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_56,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_57,
        substring_i: -1,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_58,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_59,
        substring_i: -1,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_60,
        substring_i: -2,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_61,
        substring_i: -3,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_62,
        substring_i: -4,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_63,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_64,
        substring_i: -1,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_65,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_66,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_67,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_68,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_69,
        substring_i: 0,
        result: 8,
        function: 0,
    },
    Among {
        s: &S_10_70,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_71,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_72,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_73,
        substring_i: -1,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_74,
        substring_i: -2,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_75,
        substring_i: -3,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_76,
        substring_i: -4,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_77,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_78,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_79,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_80,
        substring_i: 0,
        result: 16,
        function: 0,
    },
    Among {
        s: &S_10_81,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_82,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_83,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_84,
        substring_i: -1,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_85,
        substring_i: -2,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_86,
        substring_i: -3,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_87,
        substring_i: -4,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_88,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_89,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_90,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_91,
        substring_i: 0,
        result: 14,
        function: 0,
    },
    Among {
        s: &S_10_92,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_93,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_94,
        substring_i: -1,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_95,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_96,
        substring_i: -1,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_97,
        substring_i: -2,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_98,
        substring_i: -3,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_99,
        substring_i: -4,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_100,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_101,
        substring_i: -1,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_102,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_103,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_104,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_105,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_106,
        substring_i: 0,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_107,
        substring_i: -1,
        result: 7,
        function: 0,
    },
    Among {
        s: &S_10_108,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_10_109,
        substring_i: -1,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_10_110,
        substring_i: -2,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_10_111,
        substring_i: -3,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_10_112,
        substring_i: -4,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_10_113,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_114,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_115,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_116,
        substring_i: -2,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_117,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_118,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_119,
        substring_i: -2,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_120,
        substring_i: -3,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_121,
        substring_i: -4,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_122,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_123,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_124,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_125,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_126,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_127,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_128,
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_129,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_10_130,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_131,
        substring_i: -1,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_132,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_133,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_134,
        substring_i: -1,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_135,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_136,
        substring_i: -1,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_137,
        substring_i: -2,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_138,
        substring_i: -3,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_139,
        substring_i: -4,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_140,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_141,
        substring_i: -1,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_142,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_143,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_144,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_145,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_146,
        substring_i: 0,
        result: 13,
        function: 0,
    },
    Among {
        s: &S_10_147,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_148,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_149,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_150,
        substring_i: -1,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_151,
        substring_i: -2,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_152,
        substring_i: -3,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_153,
        substring_i: -4,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_154,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_155,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_156,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_157,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_158,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_159,
        substring_i: -1,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_160,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_161,
        substring_i: -1,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_162,
        substring_i: 0,
        result: 18,
        function: 0,
    },
    Among {
        s: &S_10_163,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_164,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_165,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_166,
        substring_i: -1,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_167,
        substring_i: -2,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_168,
        substring_i: -3,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_169,
        substring_i: -4,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_170,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_171,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_172,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_173,
        substring_i: 0,
        result: 15,
        function: 0,
    },
    Among {
        s: &S_10_174,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_175,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_176,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_177,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_178,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_179,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_180,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_181,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_182,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_183,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_184,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_185,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_186,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_187,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_188,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_189,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_190,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_191,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_192,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_193,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_194,
        substring_i: -4,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_10_195,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_196,
        substring_i: -1,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_197,
        substring_i: -2,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_198,
        substring_i: -3,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_199,
        substring_i: -4,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_200,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_201,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_202,
        substring_i: -1,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_203,
        substring_i: -2,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_204,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_205,
        substring_i: -1,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_206,
        substring_i: -2,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_207,
        substring_i: -3,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_208,
        substring_i: -4,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_209,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_210,
        substring_i: -1,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_211,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_212,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_213,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_214,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_215,
        substring_i: 0,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_216,
        substring_i: -1,
        result: 9,
        function: 0,
    },
    Among {
        s: &S_10_217,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_218,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_219,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_220,
        substring_i: -1,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_221,
        substring_i: -2,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_222,
        substring_i: -3,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_223,
        substring_i: -4,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_224,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_225,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_226,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_227,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_228,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_229,
        substring_i: -1,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_230,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_231,
        substring_i: -1,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_232,
        substring_i: 0,
        result: 17,
        function: 0,
    },
    Among {
        s: &S_10_233,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_234,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_235,
        substring_i: -1,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_236,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_237,
        substring_i: -1,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_238,
        substring_i: -2,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_239,
        substring_i: -3,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_240,
        substring_i: -4,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_241,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_242,
        substring_i: -1,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_243,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_244,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_245,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_246,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_247,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_248,
        substring_i: -1,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_249,
        substring_i: 0,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_250,
        substring_i: -1,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_251,
        substring_i: -2,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_252,
        substring_i: -3,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_253,
        substring_i: -4,
        result: 10,
        function: 0,
    },
    Among {
        s: &S_10_254,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_255,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_256,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_257,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_258,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_259,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_260,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_261,
        substring_i: -2,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_262,
        substring_i: -3,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_263,
        substring_i: -4,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_264,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_265,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_266,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_267,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_268,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_269,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_270,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_271,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_272,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_10_273,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_274,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_275,
        substring_i: -1,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_276,
        substring_i: -1,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_277,
        substring_i: -3,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_278,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_279,
        substring_i: -1,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_280,
        substring_i: -2,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_281,
        substring_i: -3,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_282,
        substring_i: -4,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_283,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_284,
        substring_i: -1,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_285,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_286,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_287,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_288,
        substring_i: 0,
        result: 11,
        function: 0,
    },
    Among {
        s: &S_10_289,
        substring_i: 0,
        result: 11,
        function: 0,
    },
];

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.x.i_p1 = z.l;
    {
        ret = out_grouping_u(z, &G_V1, 97, 252, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    {
        ret = in_grouping_u(z, &G_V1, 97, 252, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    z.x.i_p1 = z.c;
    return 1;
}

fn r_emphasis(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if (((z.c - 1) <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
            z.lb = v_1;
            return 0;
        }
        among_var = find_among_b(z, &A_0, None);
        if !(among_var != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    {
        v_2 = (z.l - z.c);
        {
            ret = skip_b_utf8(&z.p, z.c, z.lb, 4);
            if (ret < 0) {
                return 0;
            }
            z.c = ret;
        }
        z.c = (z.l - v_2);
    }
    'l1: {
        match among_var {
            1 => {
                {
                    v_3 = (z.l - z.c);
                    if (in_grouping_b_u(z, &G_GI, 97, 252, 0) != 0) {
                        return 0;
                    }
                    z.c = (z.l - v_3);
                    {
                        v_4 = (z.l - z.c);
                        'lab0: {
                            {
                                ret = r_LONGV(z);
                                if (ret == 0) {
                                    break 'lab0;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            return 0;
                        }
                        z.c = (z.l - v_4);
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
                if (in_grouping_b_u(z, &G_KI, 98, 382, 0) != 0) {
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

fn r_verb(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((540726 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            z.lb = v_1;
            return 0;
        }
        among_var = find_among_b(z, &A_1, None);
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
                if (in_grouping_b_u(z, &G_V1, 97, 252, 0) != 0) {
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

fn r_LONGV(z: &mut Z) -> i32 {
    return ((find_among_b(z, &A_2, None) != 0) as i32);
}

fn r_i_plural(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 105)) {
            z.lb = v_1;
            return 0;
        }
        z.c -= 1;
        z.bra = z.c;
        z.lb = v_1;
    }
    if (in_grouping_b_u(z, &G_RV, 97, 117, 0) != 0) {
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

fn r_special_noun_endings(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if ((((z.c - 3) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((1049120 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            z.lb = v_1;
            return 0;
        }
        among_var = find_among_b(z, &A_3, None);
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
                    ret = slice_from_s(z, 4, &S_1);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 4, &S_2);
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
            _ => {}
        }
    }
    return 1;
}

fn r_case_ending(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((1576994 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            z.lb = v_1;
            return 0;
        }
        among_var = find_among_b(z, &A_4, None);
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
                'l2: loop {
                    v_2 = (z.l - z.c);
                    'lab0: {
                        if (in_grouping_b_u(z, &G_RV, 97, 117, 0) != 0) {
                            break 'lab0;
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_2);
                    {
                        ret = r_LONGV(z);
                        if (ret <= 0) {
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
                    {
                        ret = skip_b_utf8(&z.p, z.c, z.lb, 4);
                        if (ret < 0) {
                            return 0;
                        }
                        z.c = ret;
                    }
                    z.c = (z.l - v_3);
                }
                break 'l1;
            }
            _ => {}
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

fn r_plural_three_first_cases(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if ((z.c <= z.lb)
            || (((z.p[(z.c - 1) as usize] as i32) != 100)
                && ((z.p[(z.c - 1) as usize] as i32) != 101)))
        {
            z.lb = v_1;
            return 0;
        }
        among_var = find_among_b(z, &A_6, None);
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
                    ret = slice_from_s(z, 3, &S_4);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    v_2 = (z.l - z.c);
                    'lab0: {
                        {
                            ret = r_LONGV(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        return 0;
                    }
                    z.c = (z.l - v_2);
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
                'l2: loop {
                    v_3 = (z.l - z.c);
                    'lab1: {
                        {
                            v_4 = (z.l - z.c);
                            {
                                ret = skip_b_utf8(&z.p, z.c, z.lb, 4);
                                if (ret < 0) {
                                    break 'lab1;
                                }
                                z.c = ret;
                            }
                            z.c = (z.l - v_4);
                        }
                        if ((z.c <= z.lb)
                            || (((z.p[(z.c - 1) as usize] as i32) != 115)
                                && ((z.p[(z.c - 1) as usize] as i32) != 116)))
                        {
                            among_var = 2;
                        } else {
                            among_var = find_among_b(z, &A_5, None);
                        }
                        'l3: {
                            match among_var {
                                1 => {
                                    {
                                        ret = slice_from_s(z, 1, &S_5);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                2 => {
                                    {
                                        ret = slice_del(z);
                                        if (ret < 0) {
                                            return ret;
                                        }
                                    }
                                    break 'l3;
                                }
                                _ => {}
                            }
                        }
                        break 'l2;
                    }
                    z.c = (z.l - v_3);
                    {
                        ret = slice_from_s(z, 1, &S_6);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l2;
                }
                break 'l1;
            }
            4 => {
                'l4: loop {
                    v_5 = (z.l - z.c);
                    'lab2: {
                        if (in_grouping_b_u(z, &G_RV, 97, 117, 0) != 0) {
                            break 'lab2;
                        }
                        break 'l4;
                    }
                    z.c = (z.l - v_5);
                    {
                        ret = r_LONGV(z);
                        if (ret <= 0) {
                            return ret;
                        }
                    }
                    break 'l4;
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

fn r_nu(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if (((z.c - 1) <= z.lb)
            || (((z.p[(z.c - 1) as usize] as i32) != 97)
                && ((z.p[(z.c - 1) as usize] as i32) != 117)))
        {
            z.lb = v_1;
            return 0;
        }
        if !(find_among_b(z, &A_7, None) != 0) {
            z.lb = v_1;
            return 0;
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    return 1;
}

fn r_undouble_kpt(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    if (in_grouping_b_u(z, &G_V1, 97, 252, 0) != 0) {
        return 0;
    }
    if (z.x.i_p1 > z.c) {
        return 0;
    }
    z.ket = z.c;
    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((1116160 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_8, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_from_s(z, 1, &S_7);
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

fn r_degrees(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((8706 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
        {
            z.lb = v_1;
            return 0;
        }
        among_var = find_among_b(z, &A_9, None);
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
                if (in_grouping_b_u(z, &G_RV, 97, 117, 0) != 0) {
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

fn r_substantive(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    {
        v_1 = (z.l - z.c);
        {
            ret = r_special_noun_endings(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_1);
    }
    {
        v_2 = (z.l - z.c);
        {
            ret = r_case_ending(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        {
            ret = r_plural_three_first_cases(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        {
            ret = r_degrees(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_4);
    }
    {
        v_5 = (z.l - z.c);
        {
            ret = r_i_plural(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_5);
    }
    {
        v_6 = (z.l - z.c);
        {
            ret = r_nu(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_6);
    }
    return 1;
}

fn r_verb_exceptions(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.bra = z.c;
    among_var = find_among(z, &A_10, None);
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
                    ret = slice_from_s(z, 3, &S_10);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                {
                    ret = slice_from_s(z, 3, &S_11);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 5, &S_12);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            4 => {
                {
                    ret = slice_from_s(z, 5, &S_13);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = slice_from_s(z, 5, &S_14);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = slice_from_s(z, 4, &S_15);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            7 => {
                {
                    ret = slice_from_s(z, 3, &S_16);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            8 => {
                {
                    ret = slice_from_s(z, 6, &S_17);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            9 => {
                {
                    ret = slice_from_s(z, 5, &S_18);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            10 => {
                {
                    ret = slice_from_s(z, 3, &S_19);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            11 => {
                {
                    ret = slice_from_s(z, 6, &S_20);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            12 => {
                {
                    ret = slice_from_s(z, 7, &S_21);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            13 => {
                {
                    ret = slice_from_s(z, 7, &S_22);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            14 => {
                {
                    ret = slice_from_s(z, 4, &S_23);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            15 => {
                {
                    ret = slice_from_s(z, 5, &S_24);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            16 => {
                {
                    ret = slice_from_s(z, 4, &S_25);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            17 => {
                {
                    ret = slice_from_s(z, 4, &S_26);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            18 => {
                {
                    ret = slice_from_s(z, 5, &S_27);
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
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    {
        v_1 = z.c;
        'lab0: {
            {
                ret = r_verb_exceptions(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            return 0;
        }
        z.c = v_1;
    }
    {
        v_2 = z.c;
        {
            ret = r_mark_regions(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_2;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        v_3 = (z.l - z.c);
        {
            ret = r_emphasis(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        'l1: loop {
            v_5 = (z.l - z.c);
            'lab2: {
                {
                    ret = r_verb(z);
                    if (ret == 0) {
                        break 'lab2;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            z.c = (z.l - v_5);
            {
                ret = r_substantive(z);
                if (ret < 0) {
                    return ret;
                }
            }
            break 'l1;
        }
        z.c = (z.l - v_4);
    }
    {
        v_6 = (z.l - z.c);
        {
            ret = r_undouble_kpt(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_6);
    }
    z.c = z.lb;
    return 1;
}
