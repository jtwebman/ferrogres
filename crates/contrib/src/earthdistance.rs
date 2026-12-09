//! contrib/earthdistance/earthdistance.c: `geo_distance` (the `<@>`
//! operator). The rest of the extension is SQL over cube.

use ext::old::geo::Point;
use ext::old::{Datum, Library, Registry, Result};

pub const LIBRARY: Library = Library {
    name: "earthdistance",
    register,
};

const EARTH_RADIUS: f64 = 3958.747716;
const TWO_PI: f64 = 2.0 * std::f64::consts::PI;

fn degtorad(degrees: f64) -> f64 {
    (degrees / 360.0) * TWO_PI
}

/// `geo_distance_internal`: miles on the surface between two (long, lat) points.
fn geo_distance(a: &[Datum]) -> Result<Datum> {
    let p1 = Point::from_bytes(a[0].as_bytes());
    let p2 = Point::from_bytes(a[1].as_bytes());
    let (long1, lat1) = (degtorad(p1.x), degtorad(p1.y));
    let (long2, lat2) = (degtorad(p2.x), degtorad(p2.y));
    let mut longdiff = (long1 - long2).abs();
    if longdiff > std::f64::consts::PI {
        longdiff = TWO_PI - longdiff;
    }
    let s = ((lat1 - lat2).abs() / 2.).sin();
    let l = (longdiff / 2.).sin();
    let mut sino = (s * s + lat1.cos() * lat2.cos() * l * l).sqrt();
    if sino > 1. {
        sino = 1.;
    }
    Ok(Datum::from_f64(2. * EARTH_RADIUS * sino.asin()))
}

fn register(r: &mut Registry) {
    r.old_strict(&[("geo_distance", geo_distance)]);
}
