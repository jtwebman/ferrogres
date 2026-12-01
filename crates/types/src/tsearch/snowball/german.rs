//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_german.c`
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
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 1] = [85];
static S_1: [u8; 1] = [89];
static S_2: [u8; 2] = [115, 115];
static S_3: [u8; 2] = [195, 164];
static S_4: [u8; 2] = [195, 182];
static S_5: [u8; 2] = [195, 188];
static S_6: [u8; 1] = [121];
static S_7: [u8; 1] = [117];
static S_8: [u8; 1] = [97];
static S_9: [u8; 1] = [111];
static S_10: [u8; 4] = [115, 121, 115, 116];
static S_11: [u8; 3] = [110, 105, 115];
static S_12: [u8; 1] = [108];
static S_13: [u8; 2] = [105, 103];
static S_14: [u8; 2] = [101, 114];
static S_15: [u8; 2] = [101, 110];
static S_0_1: [u8; 2] = [97, 101];
static S_0_2: [u8; 2] = [111, 101];
static S_0_3: [u8; 2] = [113, 117];
static S_0_4: [u8; 2] = [117, 101];
static S_0_5: [u8; 2] = [195, 159];
static S_1_1: [u8; 1] = [85];
static S_1_2: [u8; 1] = [89];
static S_1_3: [u8; 2] = [195, 164];
static S_1_4: [u8; 2] = [195, 182];
static S_1_5: [u8; 2] = [195, 188];
static S_2_0: [u8; 1] = [101];
static S_2_1: [u8; 2] = [101, 109];
static S_2_2: [u8; 2] = [101, 110];
static S_2_3: [u8; 7] = [101, 114, 105, 110, 110, 101, 110];
static S_2_4: [u8; 4] = [101, 114, 105, 110];
static S_2_5: [u8; 2] = [108, 110];
static S_2_6: [u8; 3] = [101, 114, 110];
static S_2_7: [u8; 2] = [101, 114];
static S_2_8: [u8; 1] = [115];
static S_2_9: [u8; 2] = [101, 115];
static S_2_10: [u8; 3] = [108, 110, 115];
static S_3_0: [u8; 4] = [116, 105, 99, 107];
static S_3_1: [u8; 4] = [112, 108, 97, 110];
static S_3_2: [u8; 6] = [103, 101, 111, 114, 100, 110];
static S_3_3: [u8; 6] = [105, 110, 116, 101, 114, 110];
static S_3_4: [u8; 2] = [116, 114];
static S_4_0: [u8; 2] = [101, 110];
static S_4_1: [u8; 2] = [101, 114];
static S_4_2: [u8; 2] = [101, 116];
static S_4_3: [u8; 2] = [115, 116];
static S_4_4: [u8; 3] = [101, 115, 116];
static S_5_0: [u8; 2] = [105, 103];
static S_5_1: [u8; 4] = [108, 105, 99, 104];
static S_6_0: [u8; 3] = [101, 110, 100];
static S_6_1: [u8; 2] = [105, 103];
static S_6_2: [u8; 3] = [117, 110, 103];
static S_6_3: [u8; 4] = [108, 105, 99, 104];
static S_6_4: [u8; 4] = [105, 115, 99, 104];
static S_6_5: [u8; 2] = [105, 107];
static S_6_6: [u8; 4] = [104, 101, 105, 116];
static S_6_7: [u8; 4] = [107, 101, 105, 116];
static G_V: [u8; 20] = [
    17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32, 8,
];
static G_ET_ENDING: [u8; 18] = [
    1, 128, 198, 227, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128,
];
static G_S_ENDING: [u8; 3] = [117, 30, 5];
static G_ST_ENDING: [u8; 3] = [117, 30, 4];
static A_0: [Among; 6] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 5,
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
        result: 3,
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
        substring_i: -4,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_0_5,
        substring_i: -5,
        result: 1,
        function: 0,
    },
];
static A_1: [Among; 6] = [
    Among {
        s: &[],
        substring_i: 0,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_1_1,
        substring_i: -1,
        result: 2,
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
        substring_i: -3,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_1_4,
        substring_i: -4,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_1_5,
        substring_i: -5,
        result: 2,
        function: 0,
    },
];
static A_2: [Among; 11] = [
    Among {
        s: &S_2_0,
        substring_i: 0,
        result: 3,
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
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_3,
        substring_i: -1,
        result: 2,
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
        result: 5,
        function: 0,
    },
    Among {
        s: &S_2_6,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_7,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_2_8,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_2_9,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_2_10,
        substring_i: -2,
        result: 5,
        function: 0,
    },
];
static A_3: [Among; 5] = [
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
];
static A_4: [Among; 5] = [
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
        result: 3,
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
        substring_i: -1,
        result: 1,
        function: 0,
    },
];
static A_5: [Among; 2] = [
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
];
static A_6: [Among; 8] = [
    Among {
        s: &S_6_0,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_1,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_2,
        substring_i: 0,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_6_3,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_6_4,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_5,
        substring_i: 0,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_6_6,
        substring_i: 0,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_6_7,
        substring_i: 0,
        result: 4,
        function: 0,
    },
];

fn r_prelude(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    {
        v_1 = z.c;
        'l1: loop {
            v_2 = z.c;
            'lab0: {
                'l2: loop {
                    v_3 = z.c;
                    'lab1: {
                        if (in_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                            break 'lab1;
                        }
                        z.bra = z.c;
                        'l3: loop {
                            v_4 = z.c;
                            'lab2: {
                                if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 117)) {
                                    break 'lab2;
                                }
                                z.c += 1;
                                z.ket = z.c;
                                if (in_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                                    break 'lab2;
                                }
                                {
                                    ret = slice_from_s(z, 1, &S_0);
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                                break 'l3;
                            }
                            z.c = v_4;
                            if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                                break 'lab1;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            if (in_grouping_u(z, &G_V, 97, 252, 0) != 0) {
                                break 'lab1;
                            }
                            {
                                ret = slice_from_s(z, 1, &S_1);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            break 'l3;
                        }
                        z.c = v_3;
                        break 'l2;
                    }
                    z.c = v_3;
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
            z.c = v_2;
            break 'l1;
        }
        z.c = v_1;
    }
    'l4: loop {
        v_5 = z.c;
        z.bra = z.c;
        among_var = find_among(z, &A_0, None);
        z.ket = z.c;
        'lab3: {
            'l5: {
                match among_var {
                    1 => {
                        {
                            ret = slice_from_s(z, 2, &S_2);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l5;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 2, &S_3);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l5;
                    }
                    3 => {
                        {
                            ret = slice_from_s(z, 2, &S_4);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l5;
                    }
                    4 => {
                        {
                            ret = slice_from_s(z, 2, &S_5);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l5;
                    }
                    5 => {
                        {
                            ret = skip_utf8(&z.p, z.c, z.l, 1);
                            if (ret < 0) {
                                break 'lab3;
                            }
                            z.c = ret;
                        }
                        break 'l5;
                    }
                    _ => {}
                }
            }
            continue 'l4;
        }
        z.c = v_5;
        break 'l4;
    }
    return 1;
}

fn r_mark_regions(z: &mut Z) -> i32 {
    let mut i_x: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    z.x.i_p1 = z.l;
    z.x.i_p2 = z.l;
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
        ret = out_grouping_u(z, &G_V, 97, 252, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    {
        ret = in_grouping_u(z, &G_V, 97, 252, 1);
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
    {
        ret = out_grouping_u(z, &G_V, 97, 252, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    {
        ret = in_grouping_u(z, &G_V, 97, 252, 1);
        if (ret < 0) {
            return 0;
        }
        z.c += ret;
    }
    z.x.i_p2 = z.c;
    return 1;
}

fn r_postlude(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    'l1: loop {
        v_1 = z.c;
        z.bra = z.c;
        among_var = find_among(z, &A_1, None);
        z.ket = z.c;
        'lab0: {
            'l2: {
                match among_var {
                    1 => {
                        {
                            ret = slice_from_s(z, 1, &S_6);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        {
                            ret = slice_from_s(z, 1, &S_7);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    3 => {
                        {
                            ret = slice_from_s(z, 1, &S_8);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    4 => {
                        {
                            ret = slice_from_s(z, 1, &S_9);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    5 => {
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
    let mut v_12: i32 = 0;
    let mut v_13: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    {
        v_1 = (z.l - z.c);
        z.ket = z.c;
        'lab0: {
            if (((z.c <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                || !(((811040 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                break 'lab0;
            }
            among_var = find_among_b(z, &A_2, None);
            if !(among_var != 0) {
                break 'lab0;
            }
            z.bra = z.c;
            {
                ret = r_R1(z);
                if (ret == 0) {
                    break 'lab0;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            'l1: {
                match among_var {
                    1 => {
                        {
                            v_2 = (z.l - z.c);
                            'lab1: {
                                if !(eq_s_b(z, 4, &S_10) != 0) {
                                    break 'lab1;
                                }
                                break 'lab0;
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
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            v_3 = (z.l - z.c);
                            z.ket = z.c;
                            'lab2: {
                                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 115)) {
                                    z.c = (z.l - v_3);
                                    break 'lab2;
                                }
                                z.c -= 1;
                                z.bra = z.c;
                                if !(eq_s_b(z, 3, &S_11) != 0) {
                                    z.c = (z.l - v_3);
                                    break 'lab2;
                                }
                                {
                                    ret = slice_del(z);
                                    if (ret < 0) {
                                        return ret;
                                    }
                                }
                            }
                        }
                        break 'l1;
                    }
                    4 => {
                        if (in_grouping_b_u(z, &G_S_ENDING, 98, 116, 0) != 0) {
                            break 'lab0;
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
                            ret = slice_from_s(z, 1, &S_12);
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
        z.c = (z.l - v_1);
    }
    {
        v_4 = (z.l - z.c);
        z.ket = z.c;
        'lab3: {
            if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                || !(((1327104 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                break 'lab3;
            }
            among_var = find_among_b(z, &A_4, None);
            if !(among_var != 0) {
                break 'lab3;
            }
            z.bra = z.c;
            {
                ret = r_R1(z);
                if (ret == 0) {
                    break 'lab3;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            'l2: {
                match among_var {
                    1 => {
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    2 => {
                        if (in_grouping_b_u(z, &G_ST_ENDING, 98, 116, 0) != 0) {
                            break 'lab3;
                        }
                        {
                            ret = skip_b_utf8(&z.p, z.c, z.lb, 3);
                            if (ret < 0) {
                                break 'lab3;
                            }
                            z.c = ret;
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l2;
                    }
                    3 => {
                        {
                            v_5 = (z.l - z.c);
                            if (in_grouping_b_u(z, &G_ET_ENDING, 85, 228, 0) != 0) {
                                break 'lab3;
                            }
                            z.c = (z.l - v_5);
                        }
                        {
                            v_6 = (z.l - z.c);
                            'lab4: {
                                if ((((z.c - 1) <= z.lb)
                                    || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                                    || !(((280576 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1)
                                        != 0))
                                {
                                    break 'lab4;
                                }
                                if !(find_among_b(z, &A_3, None) != 0) {
                                    break 'lab4;
                                }
                                break 'lab3;
                            }
                            z.c = (z.l - v_6);
                        }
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
        }
        z.c = (z.l - v_4);
    }
    {
        v_7 = (z.l - z.c);
        z.ket = z.c;
        'lab5: {
            if ((((z.c - 1) <= z.lb) || (((z.p[(z.c - 1) as usize] as i32) >> 5) != 3))
                || !(((1051024 >> ((z.p[(z.c - 1) as usize] as i32) & 31)) & 1) != 0))
            {
                break 'lab5;
            }
            among_var = find_among_b(z, &A_6, None);
            if !(among_var != 0) {
                break 'lab5;
            }
            z.bra = z.c;
            {
                ret = r_R2(z);
                if (ret == 0) {
                    break 'lab5;
                }
                if (ret < 0) {
                    return ret;
                }
            }
            'l3: {
                match among_var {
                    1 => {
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            v_8 = (z.l - z.c);
                            z.ket = z.c;
                            'lab6: {
                                if !(eq_s_b(z, 2, &S_13) != 0) {
                                    z.c = (z.l - v_8);
                                    break 'lab6;
                                }
                                z.bra = z.c;
                                {
                                    v_9 = (z.l - z.c);
                                    'lab7: {
                                        if ((z.c <= z.lb)
                                            || ((z.p[(z.c - 1) as usize] as i32) != 101))
                                        {
                                            break 'lab7;
                                        }
                                        z.c -= 1;
                                        {
                                            z.c = (z.l - v_8);
                                            break 'lab6;
                                        }
                                    }
                                    z.c = (z.l - v_9);
                                }
                                {
                                    ret = r_R2(z);
                                    if (ret == 0) {
                                        z.c = (z.l - v_8);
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
                            }
                        }
                        break 'l3;
                    }
                    2 => {
                        {
                            v_10 = (z.l - z.c);
                            'lab8: {
                                if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 101)) {
                                    break 'lab8;
                                }
                                z.c -= 1;
                                break 'lab5;
                            }
                            z.c = (z.l - v_10);
                        }
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        break 'l3;
                    }
                    3 => {
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            v_11 = (z.l - z.c);
                            z.ket = z.c;
                            'lab9: {
                                'l4: loop {
                                    v_12 = (z.l - z.c);
                                    'lab10: {
                                        if !(eq_s_b(z, 2, &S_14) != 0) {
                                            break 'lab10;
                                        }
                                        break 'l4;
                                    }
                                    z.c = (z.l - v_12);
                                    if !(eq_s_b(z, 2, &S_15) != 0) {
                                        z.c = (z.l - v_11);
                                        break 'lab9;
                                    }
                                    break 'l4;
                                }
                                z.bra = z.c;
                                {
                                    ret = r_R1(z);
                                    if (ret == 0) {
                                        z.c = (z.l - v_11);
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
                            }
                        }
                        break 'l3;
                    }
                    4 => {
                        {
                            ret = slice_del(z);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        {
                            v_13 = (z.l - z.c);
                            z.ket = z.c;
                            'lab11: {
                                if (((z.c - 1) <= z.lb)
                                    || (((z.p[(z.c - 1) as usize] as i32) != 103)
                                        && ((z.p[(z.c - 1) as usize] as i32) != 104)))
                                {
                                    z.c = (z.l - v_13);
                                    break 'lab11;
                                }
                                if !(find_among_b(z, &A_5, None) != 0) {
                                    z.c = (z.l - v_13);
                                    break 'lab11;
                                }
                                z.bra = z.c;
                                {
                                    ret = r_R2(z);
                                    if (ret == 0) {
                                        z.c = (z.l - v_13);
                                        break 'lab11;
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
                            }
                        }
                        break 'l3;
                    }
                    _ => {}
                }
            }
        }
        z.c = (z.l - v_7);
    }
    return 1;
}

pub fn stem(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    {
        v_1 = z.c;
        {
            ret = r_prelude(z);
            if (ret < 0) {
                return ret;
            }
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
        ret = r_standard_suffix(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.c = z.lb;
    {
        v_3 = z.c;
        {
            ret = r_postlude(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = v_3;
    }
    return 1;
}
