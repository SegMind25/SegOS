//! Where in the world the computer is, for its time: the places of the time
//! zones' own list, found by their city or their country.

const DIR: &str = "/usr/share/zoneinfo";
/// The system's helper that sets it.
const ZONE: &str = "/usr/lib/segos/zone";

pub struct Place {
    /// "Africa/Casablanca", as the time zone's file is called.
    pub zone: String,
    pub city: String,
    pub country: String,
}

/// All of them; none where the system has no time zones.
pub fn all() -> Vec<Place> {
    let read = |f| std::fs::read_to_string(format!("{DIR}/{f}")).unwrap_or_default();
    places(&read("zone.tab"), &read("iso3166.tab"))
}

fn places(zones: &str, countries: &str) -> Vec<Place> {
    let rows = |t: &str| -> Vec<Vec<String>> {
        t.lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| l.split('\t').map(str::to_string).collect())
            .collect()
    };
    let countries = rows(countries);
    rows(zones)
        .into_iter()
        .filter_map(|r| {
            let zone = r.get(2)?.clone();
            let country = countries.iter().find(|c| c[0] == r[0]);
            Some(Place {
                city: zone.rsplit('/').next()?.replace('_', " "),
                country: country.and_then(|c| c.get(1).cloned()).unwrap_or_default(),
                zone,
            })
        })
        .collect()
}

/// Those that `text` may mean, the likeliest first.
pub fn find<'a>(all: &'a [Place], text: &str) -> Vec<&'a Place> {
    let text = text.trim().to_lowercase().replace('_', " ");
    if text.is_empty() {
        return Vec::new();
    }
    let rank = |p: &Place| {
        let (city, country) = (p.city.to_lowercase(), p.country.to_lowercase());
        let word = |s: &str| s.split([' ', '-', '(']).any(|w| w.starts_with(&text));
        if city == text {
            Some(0)
        } else if city.starts_with(&text) {
            Some(1)
        } else if country.starts_with(&text) {
            Some(2)
        } else if word(&city) || word(&country) || p.zone.to_lowercase() == text {
            Some(3)
        } else {
            None
        }
    };
    let mut hits: Vec<_> = all.iter().filter_map(|p| Some((rank(p)?, p))).collect();
    hits.sort_by_key(|(r, _)| *r);
    hits.into_iter().map(|(_, p)| p).collect()
}

/// Minutes it is ahead of UTC there now.
pub fn offset(zone: &str) -> i64 {
    let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
    std::fs::read(format!("{DIR}/{zone}"))
        .ok()
        .and_then(|z| crate::theme::zone_offset(&z, now as i64))
        .unwrap_or(0)
}

/// The system's time zone.
pub fn now() -> Option<String> {
    let link = std::fs::read_link("/etc/localtime").ok()?;
    let (_, zone) = link.to_str()?.split_once("zoneinfo/")?;
    Some(zone.to_string())
}

/// Sets the time zone of the system under `root` (the installer, as root).
pub fn install(root: &str, zone: &str) -> std::io::Result<()> {
    let link = format!("{root}/etc/localtime");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(format!("{DIR}/{zone}"), link)
}

/// The command that sets this system's (by its administrators).
pub fn command(zone: &str) -> [&str; 4] {
    ["sudo", ZONE, "set", zone]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_found() {
        let zones = "# code\nMA\t+3339-00735\tAfrica/Casablanca\nAE\t+2518+05518\tAsia/Dubai\n\
                     US\t+404251-0740023\tAmerica/New_York\tEastern\nFR\t+4852+00220\tEurope/Paris\n";
        let names = "MA\tMorocco\nAE\tUnited Arab Emirates\nUS\tUnited States\nFR\tFrance\n";
        let all = places(zones, names);
        let first = |t: &str| find(&all, t).first().map(|p| p.zone.clone());
        assert_eq!(first("casa").as_deref(), Some("Africa/Casablanca"));
        assert_eq!(first("Morocco").as_deref(), Some("Africa/Casablanca"));
        assert_eq!(first("emirates").as_deref(), Some("Asia/Dubai"));
        assert_eq!(first("new york").as_deref(), Some("America/New_York"));
        assert_eq!(first("york").as_deref(), Some("America/New_York"));
        assert_eq!(first("nowhere"), None);
        assert_eq!(first("  "), None);
        assert_eq!(find(&all, "united").len(), 2);
    }
}
