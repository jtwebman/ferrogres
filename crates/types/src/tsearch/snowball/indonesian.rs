//! Generated from upstream `src/backend/snowball/libstemmer/stem_UTF_8_indonesian.c`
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
    pub i_prefix: i32,
    pub i_measure: i32,
}

type Z = Env<Local>;
type Call = fn(&mut Z) -> i32;

static S_0: [u8; 1] = [115];
static S_1: [u8; 1] = [115];
static S_2: [u8; 1] = [112];
static S_3: [u8; 1] = [112];
static S_4: [u8; 4] = [97, 106, 97, 114];
static S_5: [u8; 4] = [97, 106, 97, 114];
static S_6: [u8; 2] = [101, 114];
static S_0_0: [u8; 3] = [107, 97, 104];
static S_0_1: [u8; 3] = [108, 97, 104];
static S_0_2: [u8; 3] = [112, 117, 110];
static S_1_0: [u8; 3] = [110, 121, 97];
static S_1_1: [u8; 2] = [107, 117];
static S_1_2: [u8; 2] = [109, 117];
static S_2_0: [u8; 1] = [105];
static S_2_1: [u8; 2] = [97, 110];
static S_3_0: [u8; 2] = [100, 105];
static S_3_1: [u8; 2] = [107, 101];
static S_3_2: [u8; 2] = [109, 101];
static S_3_3: [u8; 3] = [109, 101, 109];
static S_3_4: [u8; 3] = [109, 101, 110];
static S_3_5: [u8; 4] = [109, 101, 110, 103];
static S_3_6: [u8; 3] = [112, 101, 109];
static S_3_7: [u8; 3] = [112, 101, 110];
static S_3_8: [u8; 4] = [112, 101, 110, 103];
static S_3_9: [u8; 3] = [116, 101, 114];
static S_4_0: [u8; 2] = [98, 101];
static S_4_1: [u8; 2] = [112, 101];
static G_VOWEL: [u8; 3] = [17, 65, 16];
static A_0: [Among; 3] = [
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
        result: 1,
        function: 0,
    },
];
static A_2: [Among; 2] = [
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
];
static A_3: [Among; 10] = [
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
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_3,
        substring_i: -1,
        result: 5,
        function: 0,
    },
    Among {
        s: &S_3_4,
        substring_i: -2,
        result: 2,
        function: 0,
    },
    Among {
        s: &S_3_5,
        substring_i: -1,
        result: 1,
        function: 0,
    },
    Among {
        s: &S_3_6,
        substring_i: 0,
        result: 6,
        function: 0,
    },
    Among {
        s: &S_3_7,
        substring_i: 0,
        result: 4,
        function: 0,
    },
    Among {
        s: &S_3_8,
        substring_i: -1,
        result: 3,
        function: 0,
    },
    Among {
        s: &S_3_9,
        substring_i: 0,
        result: 1,
        function: 0,
    },
];
static A_4: [Among; 2] = [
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
];

fn r_remove_particle(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 2) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 104) && ((z.p[(z.c - 1) as usize] as i32) != 110)))
    {
        return 0;
    }
    if !(find_among_b(z, &A_0, None) != 0) {
        return 0;
    }
    z.bra = z.c;
    {
        ret = slice_del(z);
        if (ret < 0) {
            return ret;
        }
    }
    z.x.i_measure -= 1;
    return 1;
}

fn r_remove_possessive_pronoun(z: &mut Z) -> i32 {
    let mut ret: i32 = 0;
    z.ket = z.c;
    if (((z.c - 1) <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 97) && ((z.p[(z.c - 1) as usize] as i32) != 117)))
    {
        return 0;
    }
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
    z.x.i_measure -= 1;
    return 1;
}

fn r_remove_suffix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    z.ket = z.c;
    if ((z.c <= z.lb)
        || (((z.p[(z.c - 1) as usize] as i32) != 105) && ((z.p[(z.c - 1) as usize] as i32) != 110)))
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
                'l2: loop {
                    v_1 = (z.l - z.c);
                    'lab0: {
                        if (z.x.i_prefix == 3) {
                            break 'lab0;
                        }
                        if (z.x.i_prefix == 2) {
                            break 'lab0;
                        }
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 107)) {
                            break 'lab0;
                        }
                        z.c -= 1;
                        z.bra = z.c;
                        break 'l2;
                    }
                    z.c = (z.l - v_1);
                    if (z.x.i_prefix == 1) {
                        return 0;
                    }
                    break 'l2;
                }
                break 'l1;
            }
            2 => {
                if (z.x.i_prefix > 2) {
                    return 0;
                }
                {
                    v_2 = (z.l - z.c);
                    'lab1: {
                        if ((z.c <= z.lb) || ((z.p[(z.c - 1) as usize] as i32) != 115)) {
                            break 'lab1;
                        }
                        z.c -= 1;
                        return 0;
                    }
                    z.c = (z.l - v_2);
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
    z.x.i_measure -= 1;
    return 1;
}

fn r_remove_first_order_prefix(z: &mut Z) -> i32 {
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
    z.bra = z.c;
    if (((z.c + 1) >= z.l)
        || (((z.p[(z.c + 1) as usize] as i32) != 105) && ((z.p[(z.c + 1) as usize] as i32) != 101)))
    {
        return 0;
    }
    among_var = find_among(z, &A_3, None);
    if !(among_var != 0) {
        return 0;
    }
    z.ket = z.c;
    'l1: {
        match among_var {
            1 => {
                {
                    ret = slice_del(z);
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.x.i_prefix = 1;
                z.x.i_measure -= 1;
                break 'l1;
            }
            2 => {
                'l2: loop {
                    v_1 = z.c;
                    'lab0: {
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                            break 'lab0;
                        }
                        z.c += 1;
                        {
                            v_2 = z.c;
                            if (in_grouping_u(z, &G_VOWEL, 97, 117, 0) != 0) {
                                break 'lab0;
                            }
                            z.c = v_2;
                        }
                        z.ket = z.c;
                        {
                            ret = slice_from_s(z, 1, &S_0);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.x.i_prefix = 1;
                        z.x.i_measure -= 1;
                        break 'l2;
                    }
                    z.c = v_1;
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    z.x.i_prefix = 1;
                    z.x.i_measure -= 1;
                    break 'l2;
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
                z.x.i_prefix = 3;
                z.x.i_measure -= 1;
                break 'l1;
            }
            4 => {
                'l3: loop {
                    v_3 = z.c;
                    'lab1: {
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 121)) {
                            break 'lab1;
                        }
                        z.c += 1;
                        {
                            v_4 = z.c;
                            if (in_grouping_u(z, &G_VOWEL, 97, 117, 0) != 0) {
                                break 'lab1;
                            }
                            z.c = v_4;
                        }
                        z.ket = z.c;
                        {
                            ret = slice_from_s(z, 1, &S_1);
                            if (ret < 0) {
                                return ret;
                            }
                        }
                        z.x.i_prefix = 3;
                        z.x.i_measure -= 1;
                        break 'l3;
                    }
                    z.c = v_3;
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    z.x.i_prefix = 3;
                    z.x.i_measure -= 1;
                    break 'l3;
                }
                break 'l1;
            }
            5 => {
                z.x.i_prefix = 1;
                z.x.i_measure -= 1;
                'l4: loop {
                    v_5 = z.c;
                    'lab2: {
                        {
                            v_6 = z.c;
                            if (in_grouping_u(z, &G_VOWEL, 97, 117, 0) != 0) {
                                break 'lab2;
                            }
                            z.c = v_6;
                            {
                                ret = slice_from_s(z, 1, &S_2);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                        }
                        break 'l4;
                    }
                    z.c = v_5;
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l4;
                }
                break 'l1;
            }
            6 => {
                z.x.i_prefix = 3;
                z.x.i_measure -= 1;
                'l5: loop {
                    v_7 = z.c;
                    'lab3: {
                        {
                            v_8 = z.c;
                            if (in_grouping_u(z, &G_VOWEL, 97, 117, 0) != 0) {
                                break 'lab3;
                            }
                            z.c = v_8;
                            {
                                ret = slice_from_s(z, 1, &S_3);
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                        }
                        break 'l5;
                    }
                    z.c = v_7;
                    {
                        ret = slice_del(z);
                        if (ret < 0) {
                            return ret;
                        }
                    }
                    break 'l5;
                }
                break 'l1;
            }
            _ => {}
        }
    }
    return 1;
}

fn r_remove_second_order_prefix(z: &mut Z) -> i32 {
    let mut among_var: i32 = 0;
    let mut ret: i32 = 0;
    let mut v_1: i32 = 0;
    let mut v_2: i32 = 0;
    z.bra = z.c;
    if (((z.c + 1) >= z.l) || ((z.p[(z.c + 1) as usize] as i32) != 101)) {
        return 0;
    }
    among_var = find_among(z, &A_4, None);
    if !(among_var != 0) {
        return 0;
    }
    'l1: {
        match among_var {
            1 => {
                'l2: loop {
                    v_1 = z.c;
                    'lab0: {
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 114)) {
                            break 'lab0;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        z.x.i_prefix = 2;
                        break 'l2;
                    }
                    z.c = v_1;
                    'lab1: {
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 108)) {
                            break 'lab1;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        if !(eq_s(z, 4, &S_4) != 0) {
                            break 'lab1;
                        }
                        break 'l2;
                    }
                    z.c = v_1;
                    z.ket = z.c;
                    z.x.i_prefix = 2;
                    break 'l2;
                }
                break 'l1;
            }
            2 => {
                'l3: loop {
                    v_2 = z.c;
                    'lab2: {
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 114)) {
                            break 'lab2;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        break 'l3;
                    }
                    z.c = v_2;
                    'lab3: {
                        if ((z.c == z.l) || ((z.p[(z.c) as usize] as i32) != 108)) {
                            break 'lab3;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        if !(eq_s(z, 4, &S_5) != 0) {
                            break 'lab3;
                        }
                        break 'l3;
                    }
                    z.c = v_2;
                    z.ket = z.c;
                    if (out_grouping_u(z, &G_VOWEL, 97, 117, 0) != 0) {
                        return 0;
                    }
                    if !(eq_s(z, 2, &S_6) != 0) {
                        return 0;
                    }
                    break 'l3;
                }
                z.x.i_prefix = 4;
                break 'l1;
            }
            _ => {}
        }
    }
    z.x.i_measure -= 1;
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
    let mut v_10: i32 = 0;
    let mut v_2: i32 = 0;
    let mut v_3: i32 = 0;
    let mut v_4: i32 = 0;
    let mut v_5: i32 = 0;
    let mut v_6: i32 = 0;
    let mut v_7: i32 = 0;
    let mut v_8: i32 = 0;
    let mut v_9: i32 = 0;
    z.x.i_measure = 0;
    {
        v_1 = z.c;
        'l1: loop {
            v_2 = z.c;
            'lab1: {
                {
                    ret = out_grouping_u(z, &G_VOWEL, 97, 117, 1);
                    if (ret < 0) {
                        break 'lab1;
                    }
                    z.c += ret;
                }
                z.x.i_measure += 1;
                continue 'l1;
            }
            z.c = v_2;
            break 'l1;
        }
        z.c = v_1;
    }
    if (z.x.i_measure <= 2) {
        return 0;
    }
    z.x.i_prefix = 0;
    z.lb = z.c;
    z.c = z.l;
    {
        v_3 = (z.l - z.c);
        {
            ret = r_remove_particle(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_3);
    }
    if (z.x.i_measure <= 2) {
        return 0;
    }
    {
        v_4 = (z.l - z.c);
        {
            ret = r_remove_possessive_pronoun(z);
            if (ret < 0) {
                return ret;
            }
        }
        z.c = (z.l - v_4);
    }
    z.c = z.lb;
    if (z.x.i_measure <= 2) {
        return 0;
    }
    'l2: loop {
        v_5 = z.c;
        'lab2: {
            {
                v_6 = z.c;
                {
                    ret = r_remove_first_order_prefix(z);
                    if (ret == 0) {
                        break 'lab2;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                {
                    v_7 = z.c;
                    'lab3: {
                        {
                            v_8 = z.c;
                            if (z.x.i_measure <= 2) {
                                break 'lab3;
                            }
                            z.lb = z.c;
                            z.c = z.l;
                            {
                                ret = r_remove_suffix(z);
                                if (ret == 0) {
                                    break 'lab3;
                                }
                                if (ret < 0) {
                                    return ret;
                                }
                            }
                            z.c = z.lb;
                            z.c = v_8;
                        }
                        if (z.x.i_measure <= 2) {
                            break 'lab3;
                        }
                        {
                            ret = r_remove_second_order_prefix(z);
                            if (ret == 0) {
                                break 'lab3;
                            }
                            if (ret < 0) {
                                return ret;
                            }
                        }
                    }
                    z.c = v_7;
                }
                z.c = v_6;
            }
            break 'l2;
        }
        z.c = v_5;
        {
            v_9 = z.c;
            {
                ret = r_remove_second_order_prefix(z);
                if (ret < 0) {
                    return ret;
                }
            }
            z.c = v_9;
        }
        {
            v_10 = z.c;
            'lab4: {
                if (z.x.i_measure <= 2) {
                    break 'lab4;
                }
                z.lb = z.c;
                z.c = z.l;
                {
                    ret = r_remove_suffix(z);
                    if (ret == 0) {
                        break 'lab4;
                    }
                    if (ret < 0) {
                        return ret;
                    }
                }
                z.c = z.lb;
            }
            z.c = v_10;
        }
        break 'l2;
    }
    return 1;
}
