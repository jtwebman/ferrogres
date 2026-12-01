//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_basque.c`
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

static S_0: [u8; 3] = [106, 111, 107];
static S_1: [u8; 3] = [116, 114, 97];
static S_2: [u8; 6] = [109, 105, 110, 117, 116, 117];
static S_3: [u8; 1] = [122];
static S_0_0: [u8; 4] = [105, 100, 101, 97];
static S_0_1: [u8; 5] = [98, 105, 100, 101, 97];
static S_0_2: [u8; 5] = [107, 105, 100, 101, 97];
static S_0_3: [u8; 5] = [112, 105, 100, 101, 97];
static S_0_4: [u8; 6] = [107, 117, 110, 100, 101, 97];
static S_0_5: [u8; 5] = [103, 97, 108, 101, 97];
static S_0_6: [u8; 6] = [116, 97, 105, 108, 101, 97];
static S_0_7: [u8; 7] = [116, 122, 97, 105, 108, 101, 97];
static S_0_8: [u8; 5] = [103, 117, 110, 101, 97];
static S_0_9: [u8; 5] = [107, 117, 110, 101, 97];
static S_0_10: [u8; 5] = [116, 122, 97, 103, 97];
static S_0_11: [u8; 4] = [103, 97, 105, 97];
static S_0_12: [u8; 5] = [97, 108, 100, 105, 97];
static S_0_13: [u8; 6] = [116, 97, 108, 100, 105, 97];
static S_0_14: [u8; 5] = [107, 97, 114, 105, 97];
static S_0_15: [u8; 6] = [103, 97, 114, 114, 105, 97];
static S_0_16: [u8; 6] = [107, 97, 114, 114, 105, 97];
static S_0_17: [u8; 2] = [107, 97];
static S_0_18: [u8; 5] = [116, 122, 97, 107, 97];
static S_0_19: [u8; 2] = [108, 97];
static S_0_20: [u8; 4] = [109, 101, 110, 97];
static S_0_21: [u8; 4] = [112, 101, 110, 97];
static S_0_22: [u8; 4] = [107, 105, 110, 97];
static S_0_23: [u8; 5] = [101, 122, 105, 110, 97];
static S_0_24: [u8; 6] = [116, 101, 122, 105, 110, 97];
static S_0_25: [u8; 4] = [107, 117, 110, 97];
static S_0_26: [u8; 4] = [116, 117, 110, 97];
static S_0_27: [u8; 6] = [107, 105, 122, 117, 110, 97];
static S_0_28: [u8; 3] = [101, 114, 97];
static S_0_29: [u8; 4] = [98, 101, 114, 97];
static S_0_30: [u8; 7] = [97, 114, 97, 98, 101, 114, 97];
static S_0_31: [u8; 4] = [107, 101, 114, 97];
static S_0_32: [u8; 4] = [112, 101, 114, 97];
static S_0_33: [u8; 4] = [111, 114, 114, 97];
static S_0_34: [u8; 5] = [107, 111, 114, 114, 97];
static S_0_35: [u8; 4] = [100, 117, 114, 97];
static S_0_36: [u8; 4] = [103, 117, 114, 97];
static S_0_37: [u8; 4] = [107, 117, 114, 97];
static S_0_38: [u8; 4] = [116, 117, 114, 97];
static S_0_39: [u8; 3] = [101, 116, 97];
static S_0_40: [u8; 4] = [107, 101, 116, 97];
static S_0_41: [u8; 6] = [103, 97, 105, 108, 117, 97];
static S_0_42: [u8; 3] = [101, 122, 97];
static S_0_43: [u8; 6] = [101, 114, 114, 101, 122, 97];
static S_0_44: [u8; 3] = [116, 122, 97];
static S_0_45: [u8; 6] = [103, 97, 105, 116, 122, 97];
static S_0_46: [u8; 6] = [107, 97, 105, 116, 122, 97];
static S_0_47: [u8; 6] = [107, 117, 110, 116, 122, 97];
static S_0_48: [u8; 3] = [105, 100, 101];
static S_0_49: [u8; 4] = [98, 105, 100, 101];
static S_0_50: [u8; 4] = [107, 105, 100, 101];
static S_0_51: [u8; 4] = [112, 105, 100, 101];
static S_0_52: [u8; 5] = [107, 117, 110, 100, 101];
static S_0_53: [u8; 5] = [116, 122, 97, 107, 101];
static S_0_54: [u8; 5] = [116, 122, 101, 107, 101];
static S_0_55: [u8; 2] = [108, 101];
static S_0_56: [u8; 4] = [103, 97, 108, 101];
static S_0_57: [u8; 5] = [116, 97, 105, 108, 101];
static S_0_58: [u8; 6] = [116, 122, 97, 105, 108, 101];
static S_0_59: [u8; 4] = [103, 117, 110, 101];
static S_0_60: [u8; 4] = [107, 117, 110, 101];
static S_0_61: [u8; 3] = [116, 122, 101];
static S_0_62: [u8; 4] = [97, 116, 122, 101];
static S_0_63: [u8; 3] = [103, 97, 105];
static S_0_64: [u8; 4] = [97, 108, 100, 105];
static S_0_65: [u8; 5] = [116, 97, 108, 100, 105];
static S_0_66: [u8; 2] = [107, 105];
static S_0_67: [u8; 3] = [97, 114, 105];
static S_0_68: [u8; 4] = [107, 97, 114, 105];
static S_0_69: [u8; 4] = [108, 97, 114, 105];
static S_0_70: [u8; 4] = [116, 97, 114, 105];
static S_0_71: [u8; 5] = [101, 116, 97, 114, 105];
static S_0_72: [u8; 5] = [103, 97, 114, 114, 105];
static S_0_73: [u8; 5] = [107, 97, 114, 114, 105];
static S_0_74: [u8; 5] = [97, 114, 97, 122, 105];
static S_0_75: [u8; 6] = [116, 97, 114, 97, 122, 105];
static S_0_76: [u8; 2] = [97, 110];
static S_0_77: [u8; 3] = [101, 97, 110];
static S_0_78: [u8; 4] = [114, 101, 97, 110];
static S_0_79: [u8; 3] = [107, 97, 110];
static S_0_80: [u8; 4] = [101, 116, 97, 110];
static S_0_81: [u8; 7] = [97, 116, 115, 101, 100, 101, 110];
static S_0_82: [u8; 3] = [109, 101, 110];
static S_0_83: [u8; 3] = [112, 101, 110];
static S_0_84: [u8; 3] = [107, 105, 110];
static S_0_85: [u8; 5] = [114, 101, 107, 105, 110];
static S_0_86: [u8; 4] = [101, 122, 105, 110];
static S_0_87: [u8; 5] = [116, 101, 122, 105, 110];
static S_0_88: [u8; 3] = [116, 117, 110];
static S_0_89: [u8; 5] = [107, 105, 122, 117, 110];
static S_0_90: [u8; 2] = [103, 111];
static S_0_91: [u8; 3] = [97, 103, 111];
static S_0_92: [u8; 3] = [116, 105, 111];
static S_0_93: [u8; 4] = [100, 97, 107, 111];
static S_0_94: [u8; 2] = [111, 114];
static S_0_95: [u8; 3] = [107, 111, 114];
static S_0_96: [u8; 4] = [116, 122, 97, 116];
static S_0_97: [u8; 2] = [100, 117];
static S_0_98: [u8; 5] = [103, 97, 105, 108, 117];
static S_0_99: [u8; 2] = [116, 117];
static S_0_100: [u8; 3] = [97, 116, 117];
static S_0_101: [u8; 6] = [97, 108, 100, 97, 116, 117];
static S_0_102: [u8; 4] = [116, 97, 116, 117];
static S_0_103: [u8; 6] = [98, 97, 100, 105, 116, 117];
static S_0_104: [u8; 2] = [101, 122];
static S_0_105: [u8; 5] = [101, 114, 114, 101, 122];
static S_0_106: [u8; 4] = [116, 122, 101, 122];
static S_0_107: [u8; 5] = [103, 97, 105, 116, 122];
static S_0_108: [u8; 5] = [107, 97, 105, 116, 122];
static S_1_0: [u8; 3] = [97, 100, 97];
static S_1_1: [u8; 4] = [107, 97, 100, 97];
static S_1_2: [u8; 4] = [97, 110, 100, 97];
static S_1_3: [u8; 5] = [100, 101, 110, 100, 97];
static S_1_4: [u8; 5] = [103, 97, 98, 101, 97];
static S_1_5: [u8; 5] = [107, 97, 98, 101, 97];
static S_1_6: [u8; 5] = [97, 108, 100, 101, 97];
static S_1_7: [u8; 6] = [107, 97, 108, 100, 101, 97];
static S_1_8: [u8; 6] = [116, 97, 108, 100, 101, 97];
static S_1_9: [u8; 5] = [111, 114, 100, 101, 97];
static S_1_10: [u8; 5] = [122, 97, 108, 101, 97];
static S_1_11: [u8; 6] = [116, 122, 97, 108, 101, 97];
static S_1_12: [u8; 5] = [103, 105, 108, 101, 97];
static S_1_13: [u8; 4] = [101, 109, 101, 97];
static S_1_14: [u8; 5] = [107, 117, 109, 101, 97];
static S_1_15: [u8; 3] = [110, 101, 97];
static S_1_16: [u8; 4] = [101, 110, 101, 97];
static S_1_17: [u8; 6] = [122, 105, 111, 110, 101, 97];
static S_1_18: [u8; 4] = [117, 110, 101, 97];
static S_1_19: [u8; 5] = [103, 117, 110, 101, 97];
static S_1_20: [u8; 3] = [112, 101, 97];
static S_1_21: [u8; 6] = [97, 117, 114, 114, 101, 97];
static S_1_22: [u8; 3] = [116, 101, 97];
static S_1_23: [u8; 5] = [107, 111, 116, 101, 97];
static S_1_24: [u8; 5] = [97, 114, 116, 101, 97];
static S_1_25: [u8; 5] = [111, 115, 116, 101, 97];
static S_1_26: [u8; 5] = [101, 116, 120, 101, 97];
static S_1_27: [u8; 2] = [103, 97];
static S_1_28: [u8; 4] = [97, 110, 103, 97];
static S_1_29: [u8; 4] = [103, 97, 105, 97];
static S_1_30: [u8; 5] = [97, 108, 100, 105, 97];
static S_1_31: [u8; 6] = [116, 97, 108, 100, 105, 97];
static S_1_32: [u8; 6] = [104, 97, 110, 100, 105, 97];
static S_1_33: [u8; 6] = [109, 101, 110, 100, 105, 97];
static S_1_34: [u8; 4] = [103, 101, 105, 97];
static S_1_35: [u8; 4] = [101, 103, 105, 97];
static S_1_36: [u8; 5] = [100, 101, 103, 105, 97];
static S_1_37: [u8; 5] = [116, 101, 103, 105, 97];
static S_1_38: [u8; 5] = [110, 97, 104, 105, 97];
static S_1_39: [u8; 4] = [111, 104, 105, 97];
static S_1_40: [u8; 3] = [107, 105, 97];
static S_1_41: [u8; 5] = [116, 111, 107, 105, 97];
static S_1_42: [u8; 3] = [111, 105, 97];
static S_1_43: [u8; 4] = [107, 111, 105, 97];
static S_1_44: [u8; 4] = [97, 114, 105, 97];
static S_1_45: [u8; 5] = [107, 97, 114, 105, 97];
static S_1_46: [u8; 5] = [108, 97, 114, 105, 97];
static S_1_47: [u8; 5] = [116, 97, 114, 105, 97];
static S_1_48: [u8; 4] = [101, 114, 105, 97];
static S_1_49: [u8; 5] = [107, 101, 114, 105, 97];
static S_1_50: [u8; 5] = [116, 101, 114, 105, 97];
static S_1_51: [u8; 6] = [103, 97, 114, 114, 105, 97];
static S_1_52: [u8; 6] = [108, 97, 114, 114, 105, 97];
static S_1_53: [u8; 6] = [107, 105, 114, 114, 105, 97];
static S_1_54: [u8; 5] = [100, 117, 114, 105, 97];
static S_1_55: [u8; 4] = [97, 115, 105, 97];
static S_1_56: [u8; 3] = [116, 105, 97];
static S_1_57: [u8; 4] = [101, 122, 105, 97];
static S_1_58: [u8; 5] = [98, 105, 122, 105, 97];
static S_1_59: [u8; 6] = [111, 110, 116, 122, 105, 97];
static S_1_60: [u8; 2] = [107, 97];
static S_1_61: [u8; 4] = [106, 111, 107, 97];
static S_1_62: [u8; 5] = [97, 117, 114, 107, 97];
static S_1_63: [u8; 3] = [115, 107, 97];
static S_1_64: [u8; 3] = [120, 107, 97];
static S_1_65: [u8; 3] = [122, 107, 97];
static S_1_66: [u8; 6] = [103, 105, 98, 101, 108, 97];
static S_1_67: [u8; 4] = [103, 101, 108, 97];
static S_1_68: [u8; 5] = [107, 97, 105, 108, 97];
static S_1_69: [u8; 5] = [115, 107, 105, 108, 97];
static S_1_70: [u8; 4] = [116, 105, 108, 97];
static S_1_71: [u8; 3] = [111, 108, 97];
static S_1_72: [u8; 2] = [110, 97];
static S_1_73: [u8; 4] = [107, 97, 110, 97];
static S_1_74: [u8; 3] = [101, 110, 97];
static S_1_75: [u8; 7] = [103, 97, 114, 114, 101, 110, 97];
static S_1_76: [u8; 7] = [103, 101, 114, 114, 101, 110, 97];
static S_1_77: [u8; 6] = [117, 114, 114, 101, 110, 97];
static S_1_78: [u8; 5] = [122, 97, 105, 110, 97];
static S_1_79: [u8; 6] = [116, 122, 97, 105, 110, 97];
static S_1_80: [u8; 4] = [107, 105, 110, 97];
static S_1_81: [u8; 4] = [109, 105, 110, 97];
static S_1_82: [u8; 5] = [103, 97, 114, 110, 97];
static S_1_83: [u8; 3] = [117, 110, 97];
static S_1_84: [u8; 4] = [100, 117, 110, 97];
static S_1_85: [u8; 5] = [97, 115, 117, 110, 97];
static S_1_86: [u8; 6] = [116, 97, 115, 117, 110, 97];
static S_1_87: [u8; 5] = [111, 110, 100, 111, 97];
static S_1_88: [u8; 6] = [107, 111, 110, 100, 111, 97];
static S_1_89: [u8; 4] = [110, 103, 111, 97];
static S_1_90: [u8; 4] = [122, 105, 111, 97];
static S_1_91: [u8; 3] = [107, 111, 97];
static S_1_92: [u8; 5] = [116, 97, 107, 111, 97];
static S_1_93: [u8; 4] = [122, 107, 111, 97];
static S_1_94: [u8; 3] = [110, 111, 97];
static S_1_95: [u8; 5] = [122, 105, 110, 111, 97];
static S_1_96: [u8; 4] = [97, 114, 111, 97];
static S_1_97: [u8; 5] = [116, 97, 114, 111, 97];
static S_1_98: [u8; 5] = [122, 97, 114, 111, 97];
static S_1_99: [u8; 4] = [101, 114, 111, 97];
static S_1_100: [u8; 4] = [111, 114, 111, 97];
static S_1_101: [u8; 4] = [111, 115, 111, 97];
static S_1_102: [u8; 3] = [116, 111, 97];
static S_1_103: [u8; 4] = [116, 116, 111, 97];
static S_1_104: [u8; 4] = [122, 116, 111, 97];
static S_1_105: [u8; 4] = [116, 120, 111, 97];
static S_1_106: [u8; 4] = [116, 122, 111, 97];
static S_1_107: [u8; 4] = [195, 177, 111, 97];
static S_1_108: [u8; 2] = [114, 97];
static S_1_109: [u8; 3] = [97, 114, 97];
static S_1_110: [u8; 4] = [100, 97, 114, 97];
static S_1_111: [u8; 5] = [108, 105, 97, 114, 97];
static S_1_112: [u8; 5] = [116, 105, 97, 114, 97];
static S_1_113: [u8; 4] = [116, 97, 114, 97];
static S_1_114: [u8; 5] = [101, 116, 97, 114, 97];
static S_1_115: [u8; 5] = [116, 122, 97, 114, 97];
static S_1_116: [u8; 4] = [98, 101, 114, 97];
static S_1_117: [u8; 4] = [107, 101, 114, 97];
static S_1_118: [u8; 4] = [112, 101, 114, 97];
static S_1_119: [u8; 3] = [111, 114, 97];
static S_1_120: [u8; 6] = [116, 122, 97, 114, 114, 97];
static S_1_121: [u8; 5] = [107, 111, 114, 114, 97];
static S_1_122: [u8; 3] = [116, 114, 97];
static S_1_123: [u8; 2] = [115, 97];
static S_1_124: [u8; 3] = [111, 115, 97];
static S_1_125: [u8; 2] = [116, 97];
static S_1_126: [u8; 3] = [101, 116, 97];
static S_1_127: [u8; 4] = [107, 101, 116, 97];
static S_1_128: [u8; 3] = [115, 116, 97];
static S_1_129: [u8; 3] = [100, 117, 97];
static S_1_130: [u8; 6] = [109, 101, 110, 100, 117, 97];
static S_1_131: [u8; 5] = [111, 114, 100, 117, 97];
static S_1_132: [u8; 5] = [108, 101, 107, 117, 97];
static S_1_133: [u8; 5] = [98, 117, 114, 117, 97];
static S_1_134: [u8; 5] = [100, 117, 114, 117, 97];
static S_1_135: [u8; 4] = [116, 115, 117, 97];
static S_1_136: [u8; 3] = [116, 117, 97];
static S_1_137: [u8; 6] = [109, 101, 110, 116, 117, 97];
static S_1_138: [u8; 5] = [101, 115, 116, 117, 97];
static S_1_139: [u8; 4] = [116, 120, 117, 97];
static S_1_140: [u8; 3] = [122, 117, 97];
static S_1_141: [u8; 4] = [116, 122, 117, 97];
static S_1_142: [u8; 2] = [122, 97];
static S_1_143: [u8; 3] = [101, 122, 97];
static S_1_144: [u8; 5] = [101, 114, 111, 122, 97];
static S_1_145: [u8; 3] = [116, 122, 97];
static S_1_146: [u8; 6] = [107, 111, 105, 116, 122, 97];
static S_1_147: [u8; 5] = [97, 110, 116, 122, 97];
static S_1_148: [u8; 6] = [103, 105, 110, 116, 122, 97];
static S_1_149: [u8; 6] = [107, 105, 110, 116, 122, 97];
static S_1_150: [u8; 6] = [107, 117, 110, 116, 122, 97];
static S_1_151: [u8; 4] = [103, 97, 98, 101];
static S_1_152: [u8; 4] = [107, 97, 98, 101];
static S_1_153: [u8; 4] = [107, 105, 100, 101];
static S_1_154: [u8; 4] = [97, 108, 100, 101];
static S_1_155: [u8; 5] = [107, 97, 108, 100, 101];
static S_1_156: [u8; 5] = [116, 97, 108, 100, 101];
static S_1_157: [u8; 4] = [111, 114, 100, 101];
static S_1_158: [u8; 2] = [103, 101];
static S_1_159: [u8; 4] = [122, 97, 108, 101];
static S_1_160: [u8; 5] = [116, 122, 97, 108, 101];
static S_1_161: [u8; 4] = [103, 105, 108, 101];
static S_1_162: [u8; 3] = [101, 109, 101];
static S_1_163: [u8; 4] = [107, 117, 109, 101];
static S_1_164: [u8; 2] = [110, 101];
static S_1_165: [u8; 5] = [122, 105, 111, 110, 101];
static S_1_166: [u8; 3] = [117, 110, 101];
static S_1_167: [u8; 4] = [103, 117, 110, 101];
static S_1_168: [u8; 2] = [112, 101];
static S_1_169: [u8; 5] = [97, 117, 114, 114, 101];
static S_1_170: [u8; 2] = [116, 101];
static S_1_171: [u8; 4] = [107, 111, 116, 101];
static S_1_172: [u8; 4] = [97, 114, 116, 101];
static S_1_173: [u8; 4] = [111, 115, 116, 101];
static S_1_174: [u8; 4] = [101, 116, 120, 101];
static S_1_175: [u8; 3] = [103, 97, 105];
static S_1_176: [u8; 2] = [100, 105];
static S_1_177: [u8; 4] = [97, 108, 100, 105];
static S_1_178: [u8; 5] = [116, 97, 108, 100, 105];
static S_1_179: [u8; 5] = [103, 101, 108, 100, 105];
static S_1_180: [u8; 5] = [104, 97, 110, 100, 105];
static S_1_181: [u8; 5] = [109, 101, 110, 100, 105];
static S_1_182: [u8; 3] = [103, 101, 105];
static S_1_183: [u8; 3] = [101, 103, 105];
static S_1_184: [u8; 4] = [100, 101, 103, 105];
static S_1_185: [u8; 4] = [116, 101, 103, 105];
static S_1_186: [u8; 4] = [110, 97, 104, 105];
static S_1_187: [u8; 3] = [111, 104, 105];
static S_1_188: [u8; 2] = [107, 105];
static S_1_189: [u8; 4] = [116, 111, 107, 105];
static S_1_190: [u8; 2] = [111, 105];
static S_1_191: [u8; 3] = [103, 111, 105];
static S_1_192: [u8; 3] = [107, 111, 105];
static S_1_193: [u8; 3] = [97, 114, 105];
static S_1_194: [u8; 4] = [107, 97, 114, 105];
static S_1_195: [u8; 4] = [108, 97, 114, 105];
static S_1_196: [u8; 4] = [116, 97, 114, 105];
static S_1_197: [u8; 5] = [103, 97, 114, 114, 105];
static S_1_198: [u8; 5] = [108, 97, 114, 114, 105];
static S_1_199: [u8; 5] = [107, 105, 114, 114, 105];
static S_1_200: [u8; 4] = [100, 117, 114, 105];
static S_1_201: [u8; 3] = [97, 115, 105];
static S_1_202: [u8; 2] = [116, 105];
static S_1_203: [u8; 5] = [111, 110, 116, 122, 105];
static S_1_204: [u8; 3] = [195, 177, 105];
static S_1_205: [u8; 2] = [97, 107];
static S_1_206: [u8; 2] = [101, 107];
static S_1_207: [u8; 5] = [116, 97, 114, 105, 107];
static S_1_208: [u8; 5] = [103, 105, 98, 101, 108];
static S_1_209: [u8; 3] = [97, 105, 108];
static S_1_210: [u8; 4] = [107, 97, 105, 108];
static S_1_211: [u8; 3] = [107, 97, 110];
static S_1_212: [u8; 3] = [116, 97, 110];
static S_1_213: [u8; 4] = [101, 116, 97, 110];
static S_1_214: [u8; 2] = [101, 110];
static S_1_215: [u8; 3] = [114, 101, 110];
static S_1_216: [u8; 6] = [103, 97, 114, 114, 101, 110];
static S_1_217: [u8; 6] = [103, 101, 114, 114, 101, 110];
static S_1_218: [u8; 5] = [117, 114, 114, 101, 110];
static S_1_219: [u8; 3] = [116, 101, 110];
static S_1_220: [u8; 4] = [116, 122, 101, 110];
static S_1_221: [u8; 4] = [122, 97, 105, 110];
static S_1_222: [u8; 5] = [116, 122, 97, 105, 110];
static S_1_223: [u8; 3] = [107, 105, 110];
static S_1_224: [u8; 3] = [109, 105, 110];
static S_1_225: [u8; 3] = [100, 117, 110];
static S_1_226: [u8; 4] = [97, 115, 117, 110];
static S_1_227: [u8; 5] = [116, 97, 115, 117, 110];
static S_1_228: [u8; 5] = [97, 105, 122, 117, 110];
static S_1_229: [u8; 4] = [111, 110, 100, 111];
static S_1_230: [u8; 5] = [107, 111, 110, 100, 111];
static S_1_231: [u8; 2] = [103, 111];
static S_1_232: [u8; 3] = [110, 103, 111];
static S_1_233: [u8; 3] = [122, 105, 111];
static S_1_234: [u8; 2] = [107, 111];
static S_1_235: [u8; 5] = [116, 114, 97, 107, 111];
static S_1_236: [u8; 4] = [116, 97, 107, 111];
static S_1_237: [u8; 5] = [101, 116, 97, 107, 111];
static S_1_238: [u8; 3] = [101, 107, 111];
static S_1_239: [u8; 6] = [116, 97, 114, 105, 107, 111];
static S_1_240: [u8; 3] = [115, 107, 111];
static S_1_241: [u8; 4] = [116, 117, 107, 111];
static S_1_242: [u8; 8] = [109, 105, 110, 117, 116, 117, 107, 111];
static S_1_243: [u8; 3] = [122, 107, 111];
static S_1_244: [u8; 2] = [110, 111];
static S_1_245: [u8; 4] = [122, 105, 110, 111];
static S_1_246: [u8; 2] = [114, 111];
static S_1_247: [u8; 3] = [97, 114, 111];
static S_1_248: [u8; 5] = [105, 103, 97, 114, 111];
static S_1_249: [u8; 4] = [116, 97, 114, 111];
static S_1_250: [u8; 4] = [122, 97, 114, 111];
static S_1_251: [u8; 3] = [101, 114, 111];
static S_1_252: [u8; 4] = [103, 105, 114, 111];
static S_1_253: [u8; 3] = [111, 114, 111];
static S_1_254: [u8; 3] = [111, 115, 111];
static S_1_255: [u8; 2] = [116, 111];
static S_1_256: [u8; 3] = [116, 116, 111];
static S_1_257: [u8; 3] = [122, 116, 111];
static S_1_258: [u8; 3] = [116, 120, 111];
static S_1_259: [u8; 3] = [116, 122, 111];
static S_1_260: [u8; 6] = [103, 105, 110, 116, 122, 111];
static S_1_261: [u8; 3] = [195, 177, 111];
static S_1_262: [u8; 2] = [122, 112];
static S_1_263: [u8; 2] = [97, 114];
static S_1_264: [u8; 3] = [100, 97, 114];
static S_1_265: [u8; 5] = [98, 101, 104, 97, 114];
static S_1_266: [u8; 5] = [122, 101, 104, 97, 114];
static S_1_267: [u8; 4] = [108, 105, 97, 114];
static S_1_268: [u8; 4] = [116, 105, 97, 114];
static S_1_269: [u8; 3] = [116, 97, 114];
static S_1_270: [u8; 4] = [116, 122, 97, 114];
static S_1_271: [u8; 2] = [111, 114];
static S_1_272: [u8; 3] = [107, 111, 114];
static S_1_273: [u8; 2] = [111, 115];
static S_1_274: [u8; 3] = [107, 101, 116];
static S_1_275: [u8; 2] = [100, 117];
static S_1_276: [u8; 5] = [109, 101, 110, 100, 117];
static S_1_277: [u8; 4] = [111, 114, 100, 117];
static S_1_278: [u8; 4] = [108, 101, 107, 117];
static S_1_279: [u8; 4] = [98, 117, 114, 117];
static S_1_280: [u8; 4] = [100, 117, 114, 117];
static S_1_281: [u8; 3] = [116, 115, 117];
static S_1_282: [u8; 2] = [116, 117];
static S_1_283: [u8; 4] = [116, 97, 116, 117];
static S_1_284: [u8; 5] = [109, 101, 110, 116, 117];
static S_1_285: [u8; 4] = [101, 115, 116, 117];
static S_1_286: [u8; 3] = [116, 120, 117];
static S_1_287: [u8; 2] = [122, 117];
static S_1_288: [u8; 3] = [116, 122, 117];
static S_1_289: [u8; 6] = [103, 105, 110, 116, 122, 117];
static S_1_290: [u8; 1] = [122];
static S_1_291: [u8; 2] = [101, 122];
static S_1_292: [u8; 4] = [101, 114, 111, 122];
static S_1_293: [u8; 2] = [116, 122];
static S_1_294: [u8; 5] = [107, 111, 105, 116, 122];
static S_2_0: [u8; 4] = [122, 108, 101, 97];
static S_2_1: [u8; 5] = [107, 101, 114, 105, 97];
static S_2_2: [u8; 2] = [108, 97];
static S_2_3: [u8; 3] = [101, 114, 97];
static S_2_4: [u8; 4] = [100, 97, 100, 101];
static S_2_5: [u8; 4] = [116, 97, 100, 101];
static S_2_6: [u8; 4] = [100, 97, 116, 101];
static S_2_7: [u8; 4] = [116, 97, 116, 101];
static S_2_8: [u8; 2] = [103, 105];
static S_2_9: [u8; 2] = [107, 105];
static S_2_10: [u8; 2] = [105, 107];
static S_2_11: [u8; 5] = [108, 97, 110, 105, 107];
static S_2_12: [u8; 3] = [114, 105, 107];
static S_2_13: [u8; 5] = [108, 97, 114, 105, 107];
static S_2_14: [u8; 4] = [122, 116, 105, 107];
static S_2_15: [u8; 2] = [103, 111];
static S_2_16: [u8; 2] = [114, 111];
static S_2_17: [u8; 3] = [101, 114, 111];
static S_2_18: [u8; 2] = [116, 111];
static G_V: [u8; 3] = [17, 65, 16];
static A_0: [Among; 109] = [
    Among {
        s: &S_0_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_2,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_3,
        substring_i: -3,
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_13,
        substring_i: -1,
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
    Among {
        s: &S_0_17,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_18,
        substring_i: -1,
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
    Among {
        s: &S_0_21,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_22,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_23,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_24,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_25,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_26,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_27,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_28,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_29,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_30,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_31,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_32,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_33,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_34,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_35,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_36,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_37,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_38,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_39,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_40,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_41,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_42,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_43,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_44,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_45,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_46,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_47,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_48,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_49,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_50,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_51,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_52,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_53,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_54,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_55,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_56,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_57,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_58,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_59,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_60,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_61,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_62,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_63,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_64,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_65,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_66,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_67,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_68,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_69,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_70,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_71,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_72,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_0_73,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_74,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_75,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_76,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_77,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_78,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_79,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_80,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_81,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_82,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_83,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_84,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_85,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_86,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_87,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_88,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_89,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_90,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_91,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_92,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_93,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_94,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_95,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_96,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_97,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_98,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_99,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_100,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_101,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_102,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_103,
        substring_i: -4,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_104,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_105,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_106,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_107,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_0_108,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_1: [Among; 295] = [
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_8,
        substring_i: -2,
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
        substring_i: -1,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_17,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_18,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_19,
        substring_i: -1,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_24,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_25,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_26,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_27,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_28,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_29,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_30,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_31,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_32,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_33,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_34,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_35,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_36,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_37,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_38,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_39,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_40,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_41,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_42,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_43,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_44,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_45,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_46,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_47,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_48,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_49,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_50,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_51,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_52,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_53,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_54,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_55,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_56,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_57,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_58,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_59,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_60,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_61,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_1_62,
        substring_i: -2,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_63,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_64,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_65,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_66,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_67,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_68,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_69,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_70,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_71,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_72,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_73,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_74,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_75,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_76,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_77,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_78,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_79,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_80,
        substring_i: -8,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_81,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_82,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_83,
        substring_i: -11,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_84,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_85,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_86,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_87,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_88,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_89,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_90,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_91,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_92,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_93,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_94,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_95,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_96,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_97,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_98,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_99,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_100,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_101,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_102,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_103,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_104,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_105,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_106,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_107,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_108,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_109,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_110,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_111,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_112,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_113,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_114,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_115,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_116,
        substring_i: -8,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_117,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_118,
        substring_i: -10,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_119,
        substring_i: -11,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_120,
        substring_i: -12,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_121,
        substring_i: -13,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_122,
        substring_i: -14,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_123,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_124,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_125,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_126,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_127,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_128,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_129,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_130,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_131,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_132,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_133,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_134,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_135,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_136,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_137,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_138,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_139,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_140,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_141,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_142,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_143,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_144,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_145,
        substring_i: -3,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_146,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_147,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_148,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_149,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_150,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_151,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_152,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_153,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_154,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_155,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_156,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_157,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_158,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_159,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_160,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_161,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_162,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_163,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_164,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_165,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_166,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_167,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_168,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_169,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_170,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_171,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_172,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_173,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_174,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_175,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_176,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_177,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_178,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_179,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_180,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_181,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_182,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_183,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_184,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_185,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_186,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_187,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_188,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_189,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_190,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_191,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_192,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_193,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_194,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_195,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_196,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_197,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_198,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_199,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_200,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_201,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_202,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_203,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_204,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_205,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_206,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_207,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_208,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_209,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_210,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_211,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_212,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_213,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_214,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_1_215,
        substring_i: -1,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_216,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_217,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_218,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_219,
        substring_i: -5,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_1_220,
        substring_i: -6,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_1_221,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_222,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_223,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_224,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_225,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_226,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_227,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_228,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_229,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_230,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_231,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_232,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_233,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_234,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_235,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_1_236,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_237,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_238,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_239,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_240,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_241,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_242,
        substring_i: -1,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_1_243,
        substring_i: -9,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_244,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_245,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_246,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_247,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_248,
        substring_i: -1,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_249,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_250,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_251,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_252,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_253,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_254,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_255,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_256,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_257,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_258,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_259,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_260,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_261,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_262,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_263,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_264,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_265,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_266,
        substring_i: -3,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_1_267,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_268,
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_269,
        substring_i: -6,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_270,
        substring_i: -7,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_271,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_272,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_273,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_274,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_275,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_276,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_277,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_278,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_279,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_280,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_281,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_282,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_283,
        substring_i: -1,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_1_284,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_285,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_286,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_287,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_288,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_289,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_290,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_291,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_292,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_293,
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_294,
        substring_i: -1,
        result: 1,
        function: 0,
    },
];
static A_2: [Among; 19] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 2,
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
        substring_i: 0,
        result: 1,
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
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_9,
        substring_i: 0,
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
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_13,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_14,
        substring_i: -4,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_2_18,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];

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
                    if (in_grouping_u(z, &G_V, 97, 117, 0) != 0) {
                        break 'lab1;
                    }
                    'l2: loop {
                        v_3 = z.c;
                        'lab2: {
                            if (out_grouping_u(z, &G_V, 97, 117, 0) != 0) {
                                break 'lab2;
                            }
                            {
                                ret = out_grouping_u(z, &G_V, 97, 117, 1);
                                if (ret < 0) {
                                    break 'lab2;
                                }
                                z.c += ret;
                            }
                            break 'l2;
                        }
                        z.c = v_3;
                        if (in_grouping_u(z, &G_V, 97, 117, 0) != 0) {
                            break 'lab1;
                        }
                        {
                            ret = in_grouping_u(z, &G_V, 97, 117, 1);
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
                if (out_grouping_u(z, &G_V, 97, 117, 0) != 0) {
                    break 'lab0;
                }
                'l3: loop {
                    v_4 = z.c;
                    'lab3: {
                        if (out_grouping_u(z, &G_V, 97, 117, 0) != 0) {
                            break 'lab3;
                        }
                        {
                            ret = out_grouping_u(z, &G_V, 97, 117, 1);
                            if (ret < 0) {
                                break 'lab3;
                            }
                            z.c += ret;
                        }
                        break 'l3;
                    }
                    z.c = v_4;
                    if (in_grouping_u(z, &G_V, 97, 117, 0) != 0) {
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
                ret = out_grouping_u(z, &G_V, 97, 117, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 117, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            z.x.i_p1 = z.c;
            {
                ret = out_grouping_u(z, &G_V, 97, 117, 1);
                if (ret < 0) {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                ret = in_grouping_u(z, &G_V, 97, 117, 1);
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

fn r_RV(z: &mut Z) -> i32 {
    return ((z.x.i_pV <= z.c) as i32);
}

fn r_R2(z: &mut Z) -> i32 {
    return ((z.x.i_p2 <= z.c) as i32);
}

fn r_R1(z: &mut Z) -> i32 {
    return ((z.x.i_p1 <= z.c) as i32);
}

fn r_aditzak(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((70566434 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
    {
        return 0;
    }
    among_var = find_among_b(z, &A_0, None);
    if !(among_var != 0) {
        return 0;
    }
    z.bra = z.c;
    'l1: {
        match among_var {
            1 => {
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
                break 'l1;
            }
            _ => {}
        }
    }
    return 1;
}

fn r_izenak(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((71162402 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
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
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 3, &S_0);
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
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            5 => {
                {
                    ret = slice_from_s(z, 3, &S_1);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            6 => {
                {
                    ret = slice_from_s(z, 6, &S_2);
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

fn r_adjetiboak(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    z.ket = z.c;
    if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
        || !(((35362 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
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

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    {
        ret = r_mark_regions(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.lb = z.c;
    z.c = z.l;
    'l1: loop {
        v_1 = (z.l - z.c);
        'lab0: {
            {
                ret = r_aditzak(z);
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
    'l2: loop {
        v_2 = (z.l - z.c);
        'lab1: {
            {
                ret = r_izenak(z);
                if (ret == 0) {
                    break 'lab1;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            continue 'l2;
        }
        z.c = (z.l - v_2);
        break 'l2;
    }
    {
        v_3 = (z.l - z.c);
        {
            ret = r_adjetiboak(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    z.c = z.lb;
    return 1;
}
