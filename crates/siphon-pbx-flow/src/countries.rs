//! The dialling conventions of the countries an organisation is most often in, so creating one starts from
//! a country rather than from four prefixes typed from memory. Each entry is a [`NumberPlan`] the operator
//! can still change before it is stored: the table suggests, the plan the operator submits is what counts.
//!
//! Every value was checked against a published source rather than recalled: the country calling codes
//! against the ITU-T E.164 assignments, the national (trunk) and international prefixes against each
//! country's numbering plan as summarised in the trunk prefix and international call prefix listings, and
//! the emergency numbers against the national emergency number listings. Where a country has a single
//! European number and older service numbers that still connect, the older ones are listed too, since a
//! number missing here is one an outbound flow does not recognise as an emergency call. **Premium prefixes
//! are left empty everywhere** on purpose: which ranges charge a premium is set nationally and changes, and
//! a wrong one would mark ordinary numbers premium.
//!
//! The time zones are the zones of each country in the IANA database, so the create form can suggest a
//! country from the zone the operator picked. One zone belongs to one country here; a test holds that.

use serde::ser::{Serialize, SerializeStruct, Serializer};

use crate::numbers::NumberPlan;

/// One country's dialling conventions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Country {
    /// ISO 3166-1 alpha-2.
    pub code: &'static str,
    /// Its English short name.
    pub name: &'static str,
    /// Its country calling code, without a `+`.
    pub calling_code: &'static str,
    /// What is dialled before a number in the same country, empty where nothing is.
    pub national_prefix: &'static str,
    /// What is dialled before a number in another country.
    pub international_prefix: &'static str,
    /// The numbers that reach the emergency services.
    pub emergency_numbers: &'static [&'static str],
    /// Its zones in the IANA time zone database.
    pub time_zones: &'static [&'static str],
}

impl Country {
    /// The country's conventions as a plan an organisation can store.
    pub fn plan(&self) -> NumberPlan {
        NumberPlan {
            country_code: self.calling_code.to_owned(),
            national_prefix: self.national_prefix.to_owned(),
            international_prefix: self.international_prefix.to_owned(),
            emergency_numbers: self
                .emergency_numbers
                .iter()
                .map(|number| (*number).to_owned())
                .collect(),
            premium_prefixes: Vec::new(),
            extension_digits: crate::numbers::DEFAULT_EXTENSION_DIGITS,
        }
    }
}

/// Written as `{code, name, plan, time_zones}`, so a form fills its plan from `plan` exactly as the plan is
/// sent back.
impl Serialize for Country {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut country = serializer.serialize_struct("Country", 4)?;
        country.serialize_field("code", self.code)?;
        country.serialize_field("name", self.name)?;
        country.serialize_field("plan", &self.plan())?;
        country.serialize_field("time_zones", self.time_zones)?;
        country.end()
    }
}

/// The conventions every country of the North American Numbering Plan shares.
const NANP_CALLING_CODE: &str = "1";
const NANP_NATIONAL_PREFIX: &str = "1";
const NANP_INTERNATIONAL_PREFIX: &str = "011";

const fn country(
    code: &'static str,
    name: &'static str,
    calling_code: &'static str,
    national_prefix: &'static str,
    international_prefix: &'static str,
    emergency_numbers: &'static [&'static str],
    time_zones: &'static [&'static str],
) -> Country {
    Country {
        code,
        name,
        calling_code,
        national_prefix,
        international_prefix,
        emergency_numbers,
        time_zones,
    }
}

/// Every country in the table, by name.
pub const COUNTRIES: &[Country] = &[
    country(
        "AU",
        "Australia",
        "61",
        "0",
        "0011",
        &["000", "112", "106"],
        &[
            "Australia/Sydney",
            "Australia/Melbourne",
            "Australia/Brisbane",
            "Australia/Lindeman",
            "Australia/Adelaide",
            "Australia/Broken_Hill",
            "Australia/Darwin",
            "Australia/Perth",
            "Australia/Eucla",
            "Australia/Hobart",
            "Australia/Lord_Howe",
            "Antarctica/Macquarie",
        ],
    ),
    country(
        "AT",
        "Austria",
        "43",
        "0",
        "00",
        &["112", "122", "133", "144"],
        &["Europe/Vienna"],
    ),
    country(
        "BE",
        "Belgium",
        "32",
        "0",
        "00",
        &["112", "101"],
        &["Europe/Brussels"],
    ),
    country(
        "BG",
        "Bulgaria",
        "359",
        "0",
        "00",
        &["112", "150", "160", "166"],
        &["Europe/Sofia"],
    ),
    country(
        "CA",
        "Canada",
        NANP_CALLING_CODE,
        NANP_NATIONAL_PREFIX,
        NANP_INTERNATIONAL_PREFIX,
        &["911"],
        &[
            "America/St_Johns",
            "America/Halifax",
            "America/Glace_Bay",
            "America/Moncton",
            "America/Goose_Bay",
            "America/Blanc-Sablon",
            "America/Toronto",
            "America/Iqaluit",
            "America/Atikokan",
            "America/Winnipeg",
            "America/Resolute",
            "America/Rankin_Inlet",
            "America/Regina",
            "America/Swift_Current",
            "America/Edmonton",
            "America/Cambridge_Bay",
            "America/Inuvik",
            "America/Creston",
            "America/Dawson_Creek",
            "America/Fort_Nelson",
            "America/Whitehorse",
            "America/Dawson",
            "America/Vancouver",
        ],
    ),
    country(
        "HR",
        "Croatia",
        "385",
        "0",
        "00",
        &["112", "192", "193", "194"],
        &["Europe/Zagreb"],
    ),
    country(
        "CY",
        "Cyprus",
        "357",
        "",
        "00",
        &["112", "199"],
        &["Asia/Nicosia", "Asia/Famagusta"],
    ),
    country(
        "CZ",
        "Czechia",
        "420",
        "",
        "00",
        &["112", "150", "155", "158"],
        &["Europe/Prague"],
    ),
    country(
        "DK",
        "Denmark",
        "45",
        "",
        "00",
        &["112"],
        &["Europe/Copenhagen"],
    ),
    country(
        "EE",
        "Estonia",
        "372",
        "",
        "00",
        &["112"],
        &["Europe/Tallinn"],
    ),
    country(
        "FI",
        "Finland",
        "358",
        "0",
        "00",
        &["112"],
        &["Europe/Helsinki"],
    ),
    country(
        "FR",
        "France",
        "33",
        "0",
        "00",
        &["112", "15", "17", "18"],
        &["Europe/Paris"],
    ),
    country(
        "DE",
        "Germany",
        "49",
        "0",
        "00",
        &["112", "110"],
        &["Europe/Berlin", "Europe/Busingen"],
    ),
    country(
        "GR",
        "Greece",
        "30",
        "",
        "00",
        &["112", "100", "166", "199"],
        &["Europe/Athens"],
    ),
    country(
        "HU",
        "Hungary",
        "36",
        "06",
        "00",
        &["112", "104", "105", "107"],
        &["Europe/Budapest"],
    ),
    country(
        "IS",
        "Iceland",
        "354",
        "",
        "00",
        &["112"],
        &["Atlantic/Reykjavik"],
    ),
    country(
        "IE",
        "Ireland",
        "353",
        "0",
        "00",
        &["112", "999"],
        &["Europe/Dublin"],
    ),
    country(
        "IT",
        "Italy",
        "39",
        "",
        "00",
        &["112", "113", "115", "118"],
        &["Europe/Rome"],
    ),
    country(
        "JP",
        "Japan",
        "81",
        "0",
        "010",
        &["110", "118", "119"],
        &["Asia/Tokyo"],
    ),
    country(
        "LV",
        "Latvia",
        "371",
        "",
        "00",
        &["112", "110", "113"],
        &["Europe/Riga"],
    ),
    country(
        "LI",
        "Liechtenstein",
        "423",
        "",
        "00",
        &["112", "117", "118", "144"],
        &["Europe/Vaduz"],
    ),
    country(
        "LT",
        "Lithuania",
        "370",
        "0",
        "00",
        &["112"],
        &["Europe/Vilnius"],
    ),
    country(
        "LU",
        "Luxembourg",
        "352",
        "",
        "00",
        &["112", "113"],
        &["Europe/Luxembourg"],
    ),
    country("MT", "Malta", "356", "", "00", &["112"], &["Europe/Malta"]),
    country(
        "NL",
        "Netherlands",
        "31",
        "0",
        "00",
        &["112"],
        &["Europe/Amsterdam"],
    ),
    country(
        "NZ",
        "New Zealand",
        "64",
        "0",
        "00",
        &["111"],
        &["Pacific/Auckland", "Pacific/Chatham"],
    ),
    country(
        "NO",
        "Norway",
        "47",
        "",
        "00",
        &["112", "110", "113"],
        &["Europe/Oslo"],
    ),
    country(
        "PL",
        "Poland",
        "48",
        "",
        "00",
        &["112", "997", "998", "999"],
        &["Europe/Warsaw"],
    ),
    country(
        "PT",
        "Portugal",
        "351",
        "",
        "00",
        &["112"],
        &["Europe/Lisbon", "Atlantic/Madeira", "Atlantic/Azores"],
    ),
    country(
        "RO",
        "Romania",
        "40",
        "0",
        "00",
        &["112"],
        &["Europe/Bucharest"],
    ),
    country(
        "SK",
        "Slovakia",
        "421",
        "0",
        "00",
        &["112", "150", "155", "158"],
        &["Europe/Bratislava"],
    ),
    country(
        "SI",
        "Slovenia",
        "386",
        "0",
        "00",
        &["112", "113"],
        &["Europe/Ljubljana"],
    ),
    country(
        "ES",
        "Spain",
        "34",
        "",
        "00",
        &["112", "091", "062"],
        &["Europe/Madrid", "Africa/Ceuta", "Atlantic/Canary"],
    ),
    country(
        "SE",
        "Sweden",
        "46",
        "0",
        "00",
        &["112"],
        &["Europe/Stockholm"],
    ),
    country(
        "CH",
        "Switzerland",
        "41",
        "0",
        "00",
        &["112", "117", "118", "144"],
        &["Europe/Zurich"],
    ),
    country(
        "GB",
        "United Kingdom",
        "44",
        "0",
        "00",
        &["999", "112"],
        &["Europe/London"],
    ),
    country(
        "US",
        "United States",
        NANP_CALLING_CODE,
        NANP_NATIONAL_PREFIX,
        NANP_INTERNATIONAL_PREFIX,
        &["911"],
        &[
            "America/New_York",
            "America/Detroit",
            "America/Kentucky/Louisville",
            "America/Kentucky/Monticello",
            "America/Indiana/Indianapolis",
            "America/Indiana/Vincennes",
            "America/Indiana/Winamac",
            "America/Indiana/Marengo",
            "America/Indiana/Petersburg",
            "America/Indiana/Vevay",
            "America/Chicago",
            "America/Indiana/Tell_City",
            "America/Indiana/Knox",
            "America/Menominee",
            "America/North_Dakota/Center",
            "America/North_Dakota/New_Salem",
            "America/North_Dakota/Beulah",
            "America/Denver",
            "America/Boise",
            "America/Phoenix",
            "America/Los_Angeles",
            "America/Anchorage",
            "America/Juneau",
            "America/Sitka",
            "America/Metlakatla",
            "America/Yakutat",
            "America/Nome",
            "America/Adak",
            "Pacific/Honolulu",
        ],
    ),
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::schedule::ZoneName;

    #[test]
    fn every_country_s_plan_is_one_an_organisation_can_store() {
        for country in COUNTRIES {
            assert_eq!(country.plan().check(), Ok(()), "{}", country.code);
        }
    }

    #[test]
    fn each_country_is_listed_once_under_its_iso_code_and_in_order_of_name() {
        let mut codes = HashSet::new();
        for country in COUNTRIES {
            assert!(
                country.code.len() == 2
                    && country.code.bytes().all(|byte| byte.is_ascii_uppercase()),
                "{} is not an ISO 3166-1 alpha-2 code",
                country.code
            );
            assert!(codes.insert(country.code), "{} twice", country.code);
            assert!(
                !country.time_zones.is_empty(),
                "{} has no zone",
                country.code
            );
        }
        let names: Vec<&str> = COUNTRIES.iter().map(|country| country.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
    }

    #[test]
    fn every_zone_is_a_real_zone_and_belongs_to_one_country() {
        let mut seen = HashSet::new();
        for country in COUNTRIES {
            for zone in country.time_zones {
                assert!(ZoneName::new(zone).is_ok(), "{zone} ({})", country.code);
                assert!(seen.insert(*zone), "{zone} is in two countries");
            }
        }
    }

    #[test]
    fn the_european_economic_area_the_uk_switzerland_and_north_america_are_covered() {
        let codes: HashSet<&str> = COUNTRIES.iter().map(|country| country.code).collect();
        for code in [
            "AT", "BE", "BG", "HR", "CY", "CZ", "DK", "EE", "FI", "FR", "DE", "GR", "HU", "IE",
            "IT", "LV", "LT", "LU", "MT", "NL", "PL", "PT", "RO", "SK", "SI", "ES", "SE", "IS",
            "LI", "NO", "GB", "CH", "US", "CA", "AU",
        ] {
            assert!(codes.contains(code), "{code} is missing");
        }
    }

    #[test]
    fn a_country_serialises_with_the_plan_a_form_sends_back() {
        let netherlands = COUNTRIES
            .iter()
            .find(|country| country.code == "NL")
            .expect("NL");
        let json = serde_json::to_value(netherlands).expect("serialise");
        assert_eq!(json["code"], "NL");
        assert_eq!(json["time_zones"][0], "Europe/Amsterdam");
        let plan: NumberPlan = serde_json::from_value(json["plan"].clone()).expect("a plan");
        assert_eq!(plan, netherlands.plan());
        assert_eq!(plan.country_code, "31");
        assert!(plan.premium_prefixes.is_empty());
    }
}
