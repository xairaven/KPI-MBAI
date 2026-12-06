//! Geometry on the Earth's surface (a sphere is accurate enough at these
//! distances: the error of the spherical model is below 0.5 %).
//!
//! Plain Pythagoras on degrees would be wrong: at latitude 48° a degree of
//! longitude is about 74 km, while a degree of latitude is about 111 km.

use hive_protocol::cc::Location;

/// Mean Earth radius (IUGG), km.
pub const EARTH_RADIUS_KM: f64 = 6371.0088;

/// Geometry for [`Location`] (a CC type, hence an extension trait).
pub trait Geo: Copy {
    /// Great-circle distance, km (haversine formula).
    fn distance_km(self, other: Self) -> f64;
    /// Initial bearing towards `other`, degrees clockwise from north (0..360).
    fn bearing_to(self, other: Self) -> f64;
    /// The point `distance_km` away along the great circle with `bearing`.
    #[must_use]
    fn offset(self, bearing_deg: f64, distance_km: f64) -> Self;
}

impl Geo for Location {
    fn distance_km(self, other: Self) -> f64 {
        let (lat1, lat2) = (self.latitude.to_radians(), other.latitude.to_radians());
        let d_lat = lat2 - lat1;
        let d_lon = (other.longitude - self.longitude).to_radians();

        let (sin_lat, sin_lon) = ((d_lat / 2.0).sin(), (d_lon / 2.0).sin());
        // a = sin²(Δφ/2) + cos φ1 · cos φ2 · sin²(Δλ/2)
        let a = sin_lat.mul_add(sin_lat, lat1.cos() * lat2.cos() * sin_lon * sin_lon);
        2.0 * EARTH_RADIUS_KM * a.sqrt().min(1.0).asin()
    }

    fn bearing_to(self, other: Self) -> f64 {
        let (lat1, lat2) = (self.latitude.to_radians(), other.latitude.to_radians());
        let d_lon = (other.longitude - self.longitude).to_radians();

        let y = d_lon.sin() * lat2.cos();
        let x = lat1
            .cos()
            .mul_add(lat2.sin(), -(lat1.sin() * lat2.cos() * d_lon.cos()));
        y.atan2(x).to_degrees().rem_euclid(360.0)
    }

    fn offset(self, bearing_deg: f64, distance_km: f64) -> Self {
        let lat1 = self.latitude.to_radians();
        let lon1 = self.longitude.to_radians();
        let bearing = bearing_deg.to_radians();
        let delta = distance_km / EARTH_RADIUS_KM; // angular distance

        let lat2 = lat1
            .sin()
            .mul_add(delta.cos(), lat1.cos() * delta.sin() * bearing.cos())
            .asin();
        let lon2 = lon1
            + (bearing.sin() * delta.sin() * lat1.cos())
                .atan2(lat1.sin().mul_add(-lat2.sin(), delta.cos()));

        Self {
            latitude: lat2.to_degrees(),
            longitude: lon2.to_degrees(),
        }
    }
}

/// `point` if it lies within the circle, otherwise the point of the circle's
/// border on the way from the center to it (a hive never leaves its area).
pub fn clamp_to_circle(point: Location, center: Location, radius_km: f64) -> Location {
    if point.distance_km(center) <= radius_km {
        point
    } else {
        center.offset(center.bearing_to(point), radius_km)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const fn point(latitude: f64, longitude: f64) -> Location {
        Location {
            latitude,
            longitude,
        }
    }

    #[test]
    fn one_degree_of_latitude_is_about_111_km() {
        let distance = point(48.0, 38.0).distance_km(point(49.0, 38.0));
        assert!((distance - 111.19).abs() < 0.01, "got {distance}");
    }

    #[test]
    fn one_degree_of_longitude_is_shorter_at_48_degrees() {
        let distance = point(48.0, 38.0).distance_km(point(48.0, 39.0));
        assert!((distance - 74.40).abs() < 0.01, "got {distance}");
    }

    #[test]
    fn bearing_to_cardinal_directions() {
        let here = point(48.7, 38.07);
        assert!(here.bearing_to(point(48.8, 38.07)).abs() < 1e-6); // north
        assert!((here.bearing_to(point(48.6, 38.07)) - 180.0).abs() < 1e-6); // south
        assert!((here.bearing_to(point(48.7, 38.17)) - 90.0).abs() < 0.1); // east
    }

    #[test]
    fn far_destination_is_clamped_to_the_area_border() {
        let center = point(48.69719, 38.066_246);
        let far = point(48.9, 38.07);

        let clamped = clamp_to_circle(far, center, 5.0);

        assert!((clamped.distance_km(center) - 5.0).abs() < 1e-6);
        // Still in the direction of the requested point.
        assert!((center.bearing_to(clamped) - center.bearing_to(far)).abs() < 1e-6);
        // A point inside stays untouched.
        assert_eq!(clamp_to_circle(center, center, 5.0), center);
    }

    /// Points in and around the operational area (eastern Ukraine).
    fn nearby() -> impl Strategy<Value = Location> {
        (48.0..49.5_f64, 37.0..39.0_f64)
            .prop_map(|(latitude, longitude)| point(latitude, longitude))
    }

    proptest! {
        #[test]
        fn distance_is_symmetric_and_non_negative(a in nearby(), b in nearby()) {
            let (ab, ba) = (a.distance_km(b), b.distance_km(a));
            prop_assert!(ab >= 0.0);
            prop_assert!((ab - ba).abs() < 1e-9);
        }

        #[test]
        fn triangle_inequality_holds(a in nearby(), b in nearby(), c in nearby()) {
            prop_assert!(a.distance_km(c) <= a.distance_km(b) + b.distance_km(c) + 1e-9);
        }

        #[test]
        fn offset_lands_at_the_requested_distance_and_bearing(
            start in nearby(), bearing in 0.0..360.0_f64, distance in 0.01..20.0_f64,
        ) {
            let end = start.offset(bearing, distance);
            prop_assert!((start.distance_km(end) - distance).abs() < 1e-6);
            let turn = (start.bearing_to(end) - bearing).rem_euclid(360.0);
            prop_assert!(turn.min(360.0 - turn) < 1e-6);
        }

        #[test]
        fn clamped_point_is_always_inside(
            target in nearby(), center in nearby(), radius in 0.5..10.0_f64,
        ) {
            let clamped = clamp_to_circle(target, center, radius);
            prop_assert!(clamped.distance_km(center) <= radius + 1e-6);
        }
    }
}
