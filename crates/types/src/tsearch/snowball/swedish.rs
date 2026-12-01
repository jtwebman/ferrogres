//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_swedish.c`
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

static S_0: [u8; 2] = [101, 116];
static S_1: [u8; 3] = [195, 182, 115];
static S_2: [u8; 4] = [102, 117, 108, 108];
static S_0_0: [u8; 3] = [102, 97, 98];
static S_0_1: [u8; 1] = [104];
static S_0_2: [u8; 3] = [112, 97, 107];
static S_0_3: [u8; 3] = [114, 97, 107];
static S_0_4: [u8; 4] = [115, 116, 97, 107];
static S_0_5: [u8; 3] = [107, 111, 109];
static S_0_6: [u8; 3] = [105, 101, 116];
static S_0_7: [u8; 3] = [99, 105, 116];
static S_0_8: [u8; 3] = [100, 105, 116];
static S_0_9: [u8; 4] = [97, 108, 105, 116];
static S_0_10: [u8; 4] = [105, 108, 105, 116];
static S_0_11: [u8; 3] = [109, 105, 116];
static S_0_12: [u8; 3] = [110, 105, 116];
static S_0_13: [u8; 3] = [112, 105, 116];
static S_0_14: [u8; 3] = [114, 105, 116];
static S_0_15: [u8; 3] = [115, 105, 116];
static S_0_16: [u8; 3] = [116, 105, 116];
static S_0_17: [u8; 3] = [117, 105, 116];
static S_0_18: [u8; 4] = [105, 118, 105, 116];
static S_0_19: [u8; 4] = [107, 118, 105, 116];
static S_0_20: [u8; 3] = [120, 105, 116];
static S_1_0: [u8; 1] = [97];
static S_1_1: [u8; 4] = [97, 114, 110, 97];
static S_1_2: [u8; 4] = [101, 114, 110, 97];
static S_1_3: [u8; 7] = [104, 101, 116, 101, 114, 110, 97];
static S_1_4: [u8; 4] = [111, 114, 110, 97];
static S_1_5: [u8; 2] = [97, 100];
static S_1_6: [u8; 1] = [101];
static S_1_7: [u8; 3] = [97, 100, 101];
static S_1_8: [u8; 4] = [97, 110, 100, 101];
static S_1_9: [u8; 4] = [97, 114, 110, 101];
static S_1_10: [u8; 3] = [97, 114, 101];
static S_1_11: [u8; 4] = [97, 115, 116, 101];
static S_1_12: [u8; 2] = [101, 110];
static S_1_13: [u8; 5] = [97, 110, 100, 101, 110];
static S_1_14: [u8; 4] = [97, 114, 101, 110];
static S_1_15: [u8; 5] = [104, 101, 116, 101, 110];
static S_1_16: [u8; 3] = [101, 114, 110];
static S_1_17: [u8; 2] = [97, 114];
static S_1_18: [u8; 2] = [101, 114];
static S_1_19: [u8; 5] = [104, 101, 116, 101, 114];
static S_1_20: [u8; 2] = [111, 114];
static S_1_21: [u8; 1] = [115];
static S_1_22: [u8; 2] = [97, 115];
static S_1_23: [u8; 5] = [97, 114, 110, 97, 115];
static S_1_24: [u8; 5] = [101, 114, 110, 97, 115];
static S_1_25: [u8; 5] = [111, 114, 110, 97, 115];
static S_1_26: [u8; 2] = [101, 115];
static S_1_27: [u8; 4] = [97, 100, 101, 115];
static S_1_28: [u8; 5] = [97, 110, 100, 101, 115];
static S_1_29: [u8; 3] = [101, 110, 115];
static S_1_30: [u8; 5] = [97, 114, 101, 110, 115];
static S_1_31: [u8; 6] = [104, 101, 116, 101, 110, 115];
static S_1_32: [u8; 4] = [101, 114, 110, 115];
static S_1_33: [u8; 2] = [97, 116];
static S_1_34: [u8; 2] = [101, 116];
static S_1_35: [u8; 5] = [97, 110, 100, 101, 116];
static S_1_36: [u8; 3] = [104, 101, 116];
static S_1_37: [u8; 3] = [97, 115, 116];
static S_2_0: [u8; 2] = [100, 100];
static S_2_1: [u8; 2] = [103, 100];
static S_2_2: [u8; 2] = [110, 110];
static S_2_3: [u8; 2] = [100, 116];
static S_2_4: [u8; 2] = [103, 116];
static S_2_5: [u8; 2] = [107, 116];
static S_2_6: [u8; 2] = [116, 116];
static S_3_0: [u8; 2] = [105, 103];
static S_3_1: [u8; 3] = [108, 105, 103];
static S_3_2: [u8; 3] = [101, 108, 115];
static S_3_3: [u8; 5] = [102, 117, 108, 108, 116];
static S_3_4: [u8; 4] = [195, 182, 115, 116];
static G_V: [u8; 19] = [17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 24, 0, 32];
static G_S_ENDING: [u8; 3] = [119, 127, 149];
static G_OST_ENDING: [u8; 2] = [173, 58];
static A_0: [Among; 21] = [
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
    Among {
        s: &S_0_9,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_10,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_11,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_12,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_13,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_14,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_15,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_16,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_17,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_18,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_19,
        substring_i: 0,
        result: -1,
        function: 0,
    },
    Among {
        s: &S_0_20,
        substring_i: 0,
        result: -1,
        function: 0,
    },
];
static A_1: [Among; 38] = [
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
        result: 1,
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
        substring_i: -4,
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
        substring_i: -3,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_10,
        substring_i: -4,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_11,
        substring_i: -5,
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
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_15,
        substring_i: -3,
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
        result: 2,
        function: 0,
    },
    Among {
        s: &S_1_22,
        substring_i: -1,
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
        substring_i: -5,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_27,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_28,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_29,
        substring_i: -8,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_30,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_31,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_32,
        substring_i: -11,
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
        result: 3,
        function: 0,
    },
    Among {
        s: &S_1_35,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_36,
        substring_i: -2,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_1_37,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_2: [Among; 7] = [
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
];
static A_3: [Among; 5] = [
    Among {
        s: &S_3_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_1,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: 0,
        result: 2,
        function: 0,
    },
];

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut i_x: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.x.i_p1 = z.l;
    {
        v_1 = z.c;
        {
            ret = skip_utf8(&z.p, z.c, z.l, 3);
            if (ret < 0) {
                return 0;
            }
            z.c = ret;
        }
        i_x = z.c;
        z.c = v_1;
    }
    {
        ret = out_grouping_u(z, &G_V, 97, 246, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    {
        ret = in_grouping_u(z, &G_V, 97, 246, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    z.x.i_p1 = z.c;
    'lab0: {
        if (z.x.i_p1 >= i_x) {
            break 'lab0;
        }
        z.x.i_p1 = i_x;
    }
    return 1;
}

fn r_et_condition(z: &mut Z) -> i32 {
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        v_1 = (z.l - z.c);
        if (out_grouping_b_u(z, &G_V, 97, 246, 0) != 0) {
            return 0;
        }
        if (in_grouping_b_u(z, &G_V, 97, 246, 0) != 0) {
            return 0;
        }
        'lab0: {
            if (z.c > z.lb) {
                break 'lab0;
            }
            return 0;
        }
        z.c = (z.l - v_1);
        {
            v_2 = (z.l - z.c);
            'lab1: {
                if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                    || !(((1059076 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
                {
                    break 'lab1;
                }
                if !(find_among_b(z, &A_0, None) != 0) {
                    break 'lab1;
                }
                return 0;
            }
            z.c = (z.l - v_2);
        }
    }
    return 1;
}

fn r_main_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        z.ket = z.c;
        if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((1851442 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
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
                'l2: loop {
                    v_2 = (z.l - z.c);
                    'lab0: {
                        if !(eq_s_b(z, 2, &S_0) != 0) {
                            break 'lab0;
                        }
                        {
                            ret = r_et_condition(z);
                            if (ret == 0) {
                                break 'lab0;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.bra = z.c;
                        break 'l2;
                    }
                    z.c = (z.l - v_2);
                    if (in_grouping_b_u(z, &G_S_ENDING, 98, 121, 0) != 0) {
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
            3 => {
                {
                    ret = r_et_condition(z);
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

fn r_consonant_pair(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    {
        if (z.c < z.x.i_p1) {
            return 0;
        }
        v_1 = z.lb;
        z.lb = z.x.i_p1;
        {
            v_2 = (z.l - z.c);
            if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                || !(((1064976 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                z.lb = v_1;
                return 0;
            }
            if !(find_among_b(z, &A_2, None) != 0) {
                z.lb = v_1;
                return 0;
            }
            z.c = (z.l - v_2);
            z.ket = z.c;
            {
                ret = skip_b_utf8(&z.p, z.c, z.lb, 1);
                if (ret < 0) {
                    z.lb = v_1;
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
        }
        z.lb = v_1;
    }
    return 1;
}

fn r_other_suffix(z: &mut Z) -> i32 {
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
        if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
            || !(((1572992 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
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
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            2 => {
                if (in_grouping_b_u(z, &G_OST_ENDING, 105, 118, 0) != 0) {
                    return 0;
                }
                {
                    ret = slice_from_s(z, 3, &S_1);
                    if (ret < 0) {
                        return ret;
                    }
                }
                break 'l1;
            }
            3 => {
                {
                    ret = slice_from_s(z, 4, &S_2);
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
            ret = r_main_suffix(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_2);
    }
    {
        v_3 = (z.l - z.c);
        {
            ret = r_consonant_pair(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    {
        v_4 = (z.l - z.c);
        {
            ret = r_other_suffix(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_4);
    }
    z.c = z.lb;
    return 1;
}
