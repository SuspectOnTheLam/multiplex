//! World cities used as workspace folder names (§2.3; M3 `city-naming`).
//! Lowercase ASCII, hyphenated, unique. Each has a country, coordinates (for
//! shell's Passport globe) and a rarity tier: a new workspace draws a tier
//! by weight (common 70, uncommon 20, rare 8, legendary 2), then a free
//! city of that tier.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use mx_proto::m3::lifecycle::{CitiesVisitedResult, CityTier, VisitedCity};
use mx_store::Queries;
use rand::Rng;
use rand::seq::SliceRandom;

use crate::daemon::Daemon;
use crate::error::ApiResult;

/// A city of the list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct City {
    pub name: &'static str,
    pub country: &'static str,
    pub lat: f64,
    pub lon: f64,
    pub tier: CityTier,
}

const fn city(
    name: &'static str,
    country: &'static str,
    lat: f64,
    lon: f64,
    tier: CityTier,
) -> City {
    City {
        name,
        country,
        lat,
        lon,
        tier,
    }
}

use CityTier::{Common, Legendary, Rare, Uncommon};

/// Every city, alphabetical.
pub const ALL: &[City] = &[
    city("aarhus", "Denmark", 56.16, 10.20, Uncommon),
    city("abidjan", "Côte d’Ivoire", 5.36, -4.01, Uncommon),
    city("abu-dhabi", "United Arab Emirates", 24.45, 54.38, Common),
    city("accra", "Ghana", 5.60, -0.19, Common),
    city("adelaide", "Australia", -34.93, 138.60, Uncommon),
    city("agra", "India", 27.18, 78.01, Uncommon),
    city("algiers", "Algeria", 36.75, 3.06, Common),
    city("almaty", "Kazakhstan", 43.24, 76.89, Uncommon),
    city("amman", "Jordan", 31.95, 35.93, Common),
    city("amsterdam", "Netherlands", 52.37, 4.90, Common),
    city("anchorage", "United States", 61.22, -149.90, Legendary),
    city("ankara", "Turkey", 39.93, 32.86, Common),
    city("antwerp", "Belgium", 51.22, 4.40, Uncommon),
    city("asmara", "Eritrea", 15.32, 38.93, Rare),
    city("astana", "Kazakhstan", 51.17, 71.45, Rare),
    city("asuncion", "Paraguay", -25.26, -57.58, Uncommon),
    city("athens", "Greece", 37.98, 23.73, Common),
    city("atlanta", "United States", 33.75, -84.39, Common),
    city("auckland", "New Zealand", -36.85, 174.76, Common),
    city("austin", "United States", 30.27, -97.74, Common),
    city("baku", "Azerbaijan", 40.41, 49.87, Uncommon),
    city("bali", "Indonesia", -8.65, 115.22, Uncommon),
    city("baltimore", "United States", 39.29, -76.61, Common),
    city("bamako", "Mali", 12.64, -8.00, Rare),
    city("bangalore", "India", 12.97, 77.59, Common),
    city("bangkok", "Thailand", 13.76, 100.50, Common),
    city("barcelona", "Spain", 41.39, 2.17, Common),
    city("bari", "Italy", 41.12, 16.87, Uncommon),
    city("basel", "Switzerland", 47.56, 7.59, Uncommon),
    city("beijing", "China", 39.90, 116.41, Common),
    city("beirut", "Lebanon", 33.89, 35.50, Common),
    city("belfast", "United Kingdom", 54.60, -5.93, Common),
    city("belgrade", "Serbia", 44.79, 20.45, Common),
    city("bergen", "Norway", 60.39, 5.32, Uncommon),
    city("berlin", "Germany", 52.52, 13.40, Common),
    city("bern", "Switzerland", 46.95, 7.45, Common),
    city("bilbao", "Spain", 43.26, -2.93, Uncommon),
    city("bogota", "Colombia", 4.71, -74.07, Common),
    city("bologna", "Italy", 44.49, 11.34, Uncommon),
    city("bordeaux", "France", 44.84, -0.58, Uncommon),
    city("boston", "United States", 42.36, -71.06, Common),
    city("brasilia", "Brazil", -15.79, -47.88, Common),
    city("bratislava", "Slovakia", 48.15, 17.11, Common),
    city("bremen", "Germany", 53.08, 8.80, Uncommon),
    city("brisbane", "Australia", -27.47, 153.03, Common),
    city("bristol", "United Kingdom", 51.45, -2.59, Common),
    city("brno", "Czechia", 49.20, 16.61, Uncommon),
    city("bruges", "Belgium", 51.21, 3.22, Rare),
    city("brussels", "Belgium", 50.85, 4.35, Common),
    city("bucharest", "Romania", 44.43, 26.10, Common),
    city("budapest", "Hungary", 47.50, 19.04, Common),
    city("buenos-aires", "Argentina", -34.60, -58.38, Common),
    city("busan", "South Korea", 35.18, 129.08, Common),
    city("cairo", "Egypt", 30.04, 31.24, Common),
    city("calgary", "Canada", 51.05, -114.07, Common),
    city("cali", "Colombia", 3.45, -76.53, Uncommon),
    city("cambridge", "United Kingdom", 52.21, 0.12, Common),
    city("canberra", "Australia", -35.28, 149.13, Common),
    city("cancun", "Mexico", 21.16, -86.85, Uncommon),
    city("cape-town", "South Africa", -33.92, 18.42, Common),
    city("caracas", "Venezuela", 10.48, -66.90, Common),
    city("cardiff", "United Kingdom", 51.48, -3.18, Uncommon),
    city("casablanca", "Morocco", 33.57, -7.59, Common),
    city("chennai", "India", 13.08, 80.27, Common),
    city("chiang-mai", "Thailand", 18.79, 98.99, Rare),
    city("chicago", "United States", 41.88, -87.63, Common),
    city("christchurch", "New Zealand", -43.53, 172.64, Uncommon),
    city("cologne", "Germany", 50.94, 6.96, Common),
    city("colombo", "Sri Lanka", 6.93, 79.86, Common),
    city("copenhagen", "Denmark", 55.68, 12.57, Common),
    city("cordoba", "Argentina", -31.42, -64.18, Uncommon),
    city("cork", "Ireland", 51.90, -8.47, Uncommon),
    city("cusco", "Peru", -13.53, -71.97, Legendary),
    city("dakar", "Senegal", 14.72, -17.47, Common),
    city("dallas", "United States", 32.78, -96.80, Common),
    city("da-nang", "Vietnam", 16.05, 108.20, Rare),
    city("delft", "Netherlands", 52.01, 4.36, Uncommon),
    city("delhi", "India", 28.61, 77.21, Common),
    city("denver", "United States", 39.74, -104.99, Common),
    city("detroit", "United States", 42.33, -83.05, Common),
    city("dhaka", "Bangladesh", 23.81, 90.41, Common),
    city("doha", "Qatar", 25.29, 51.53, Common),
    city("dresden", "Germany", 51.05, 13.74, Common),
    city("dubai", "United Arab Emirates", 25.20, 55.27, Common),
    city("dublin", "Ireland", 53.35, -6.26, Common),
    city("dubrovnik", "Croatia", 42.65, 18.09, Rare),
    city("durban", "South Africa", -29.86, 31.02, Uncommon),
    city("dusseldorf", "Germany", 51.23, 6.77, Common),
    city("edinburgh", "United Kingdom", 55.95, -3.19, Common),
    city("eindhoven", "Netherlands", 51.44, 5.47, Uncommon),
    city("florence", "Italy", 43.77, 11.26, Common),
    city("fukuoka", "Japan", 33.59, 130.40, Uncommon),
    city("galway", "Ireland", 53.27, -9.05, Rare),
    city("gdansk", "Poland", 54.35, 18.65, Uncommon),
    city("geneva", "Switzerland", 46.20, 6.14, Common),
    city("genoa", "Italy", 44.41, 8.93, Uncommon),
    city("ghent", "Belgium", 51.05, 3.72, Uncommon),
    city("glasgow", "United Kingdom", 55.86, -4.25, Common),
    city("gothenburg", "Sweden", 57.71, 11.97, Uncommon),
    city("granada", "Spain", 37.18, -3.60, Uncommon),
    city("graz", "Austria", 47.07, 15.44, Uncommon),
    city("guadalajara", "Mexico", 20.66, -103.35, Common),
    city("hamburg", "Germany", 53.55, 9.99, Common),
    city("hanoi", "Vietnam", 21.03, 105.85, Common),
    city("harare", "Zimbabwe", -17.83, 31.05, Rare),
    city("havana", "Cuba", 23.11, -82.37, Common),
    city("helsinki", "Finland", 60.17, 24.94, Common),
    city("hiroshima", "Japan", 34.39, 132.46, Uncommon),
    city("ho-chi-minh", "Vietnam", 10.82, 106.63, Common),
    city("hobart", "Australia", -42.88, 147.33, Legendary),
    city("hong-kong", "Hong Kong", 22.32, 114.17, Common),
    city("honolulu", "United States", 21.31, -157.86, Uncommon),
    city("houston", "United States", 29.76, -95.37, Common),
    city("hyderabad", "India", 17.39, 78.49, Common),
    city("innsbruck", "Austria", 47.27, 11.40, Uncommon),
    city("istanbul", "Turkey", 41.01, 28.98, Common),
    city("izmir", "Turkey", 38.42, 27.14, Uncommon),
    city("jaipur", "India", 26.91, 75.79, Uncommon),
    city("jakarta", "Indonesia", -6.21, 106.85, Common),
    city("johannesburg", "South Africa", -26.20, 28.05, Common),
    city("kampala", "Uganda", 0.35, 32.58, Uncommon),
    city("kanazawa", "Japan", 36.56, 136.66, Rare),
    city("karachi", "Pakistan", 24.86, 67.01, Common),
    city("kathmandu", "Nepal", 27.72, 85.32, Uncommon),
    city("kigali", "Rwanda", -1.94, 30.06, Rare),
    city("kingston", "Jamaica", 18.02, -76.80, Uncommon),
    city("kobe", "Japan", 34.69, 135.20, Uncommon),
    city("krakow", "Poland", 50.06, 19.94, Common),
    city("kuala-lumpur", "Malaysia", 3.139, 101.69, Common),
    city("kyiv", "Ukraine", 50.45, 30.52, Common),
    city("kyoto", "Japan", 35.01, 135.77, Common),
    city("lagos", "Nigeria", 6.52, 3.38, Common),
    city("la-paz", "Bolivia", -16.49, -68.12, Rare),
    city("lausanne", "Switzerland", 46.52, 6.63, Uncommon),
    city("leeds", "United Kingdom", 53.80, -1.55, Common),
    city("leipzig", "Germany", 51.34, 12.37, Common),
    city("leuven", "Belgium", 50.88, 4.70, Uncommon),
    city("lille", "France", 50.63, 3.06, Uncommon),
    city("lima", "Peru", -12.05, -77.04, Common),
    city("lisbon", "Portugal", 38.72, -9.14, Common),
    city("liverpool", "United Kingdom", 53.41, -2.98, Common),
    city("ljubljana", "Slovenia", 46.06, 14.51, Uncommon),
    city("lodz", "Poland", 51.76, 19.46, Uncommon),
    city("london", "United Kingdom", 51.51, -0.13, Common),
    city("los-angeles", "United States", 34.05, -118.24, Common),
    city("luanda", "Angola", -8.84, 13.23, Rare),
    city("lucerne", "Switzerland", 47.05, 8.31, Uncommon),
    city("luxembourg", "Luxembourg", 49.61, 6.13, Uncommon),
    city("lviv", "Ukraine", 49.84, 24.03, Uncommon),
    city("lyon", "France", 45.76, 4.84, Common),
    city("madison", "United States", 43.07, -89.40, Uncommon),
    city("madrid", "Spain", 40.42, -3.70, Common),
    city("malaga", "Spain", 36.72, -4.42, Uncommon),
    city("malmo", "Sweden", 55.60, 13.00, Uncommon),
    city("manchester", "United Kingdom", 53.48, -2.24, Common),
    city("manila", "Philippines", 14.60, 120.98, Common),
    city("maputo", "Mozambique", -25.97, 32.57, Rare),
    city("marrakesh", "Morocco", 31.63, -7.99, Uncommon),
    city("marseille", "France", 43.30, 5.37, Common),
    city("medellin", "Colombia", 6.24, -75.58, Common),
    city("melbourne", "Australia", -37.81, 144.96, Common),
    city("memphis", "United States", 35.15, -90.05, Uncommon),
    city("mexico-city", "Mexico", 19.43, -99.13, Common),
    city("miami", "United States", 25.76, -80.19, Common),
    city("milan", "Italy", 45.46, 9.19, Common),
    city("minneapolis", "United States", 44.98, -93.27, Common),
    city("minsk", "Belarus", 53.90, 27.56, Uncommon),
    city("mombasa", "Kenya", -4.04, 39.67, Rare),
    city("monaco", "Monaco", 43.74, 7.42, Rare),
    city("montevideo", "Uruguay", -34.90, -56.16, Common),
    city("montreal", "Canada", 45.50, -73.57, Common),
    city("moscow", "Russia", 55.76, 37.62, Common),
    city("mumbai", "India", 19.08, 72.88, Common),
    city("munich", "Germany", 48.14, 11.58, Common),
    city("muscat", "Oman", 23.59, 58.41, Rare),
    city("nagoya", "Japan", 35.18, 136.91, Uncommon),
    city("nairobi", "Kenya", -1.29, 36.82, Common),
    city("nantes", "France", 47.22, -1.55, Uncommon),
    city("naples", "Italy", 40.85, 14.27, Common),
    city("nashville", "United States", 36.16, -86.78, Common),
    city("new-orleans", "United States", 29.95, -90.07, Common),
    city("new-york", "United States", 40.71, -74.01, Common),
    city("nice", "France", 43.70, 7.27, Common),
    city("nicosia", "Cyprus", 35.19, 33.38, Rare),
    city("nuremberg", "Germany", 49.45, 11.08, Uncommon),
    city("oakland", "United States", 37.80, -122.27, Uncommon),
    city("oaxaca", "Mexico", 17.07, -96.73, Rare),
    city("odessa", "Ukraine", 46.48, 30.72, Uncommon),
    city("osaka", "Japan", 34.69, 135.50, Common),
    city("oslo", "Norway", 59.91, 10.75, Common),
    city("ottawa", "Canada", 45.42, -75.70, Common),
    city("oulu", "Finland", 65.01, 25.47, Rare),
    city("oxford", "United Kingdom", 51.75, -1.26, Common),
    city("palermo", "Italy", 38.12, 13.36, Uncommon),
    city("panama", "Panama", 8.98, -79.52, Uncommon),
    city("paris", "France", 48.86, 2.35, Common),
    city("perth", "Australia", -31.95, 115.86, Common),
    city("philadelphia", "United States", 39.95, -75.17, Common),
    city("phoenix", "United States", 33.45, -112.07, Common),
    city("porto", "Portugal", 41.15, -8.61, Common),
    city("portland", "United States", 45.52, -122.68, Common),
    city("prague", "Czechia", 50.08, 14.44, Common),
    city("pretoria", "South Africa", -25.75, 28.19, Uncommon),
    city("puebla", "Mexico", 19.04, -98.21, Uncommon),
    city("quebec", "Canada", 46.81, -71.21, Uncommon),
    city("quito", "Ecuador", -0.18, -78.47, Common),
    city("rabat", "Morocco", 34.02, -6.84, Uncommon),
    city("reykjavik", "Iceland", 64.15, -21.94, Legendary),
    city("riga", "Latvia", 56.95, 24.11, Common),
    city("rio", "Brazil", -22.91, -43.17, Common),
    city("riyadh", "Saudi Arabia", 24.71, 46.68, Common),
    city("rome", "Italy", 41.90, 12.50, Common),
    city("rotterdam", "Netherlands", 51.92, 4.48, Common),
    city("salvador", "Brazil", -12.97, -38.50, Uncommon),
    city("salzburg", "Austria", 47.81, 13.06, Uncommon),
    city("san-diego", "United States", 32.72, -117.16, Common),
    city("san-francisco", "United States", 37.77, -122.42, Common),
    city("san-jose", "United States", 37.34, -121.89, Common),
    city("santiago", "Chile", -33.45, -70.67, Common),
    city("sao-paulo", "Brazil", -23.55, -46.63, Common),
    city("sapporo", "Japan", 43.06, 141.35, Uncommon),
    city("sarajevo", "Bosnia and Herzegovina", 43.86, 18.41, Uncommon),
    city("seattle", "United States", 47.61, -122.33, Common),
    city("segovia", "Spain", 40.95, -4.12, Rare),
    city("sendai", "Japan", 38.27, 140.87, Uncommon),
    city("seoul", "South Korea", 37.57, 126.98, Common),
    city("seville", "Spain", 37.39, -5.98, Common),
    city("shanghai", "China", 31.23, 121.47, Common),
    city("shenzhen", "China", 22.54, 114.06, Common),
    city("singapore", "Singapore", 1.35, 103.82, Common),
    city("skopje", "North Macedonia", 42.00, 21.43, Uncommon),
    city("sofia", "Bulgaria", 42.70, 23.32, Common),
    city("split", "Croatia", 43.51, 16.44, Uncommon),
    city("stockholm", "Sweden", 59.33, 18.07, Common),
    city("strasbourg", "France", 48.57, 7.75, Uncommon),
    city("stuttgart", "Germany", 48.78, 9.18, Common),
    city("suva", "Fiji", -18.14, 178.44, Legendary),
    city("sydney", "Australia", -33.87, 151.21, Common),
    city("taipei", "Taiwan", 25.03, 121.57, Common),
    city("tallinn", "Estonia", 59.44, 24.75, Common),
    city("tampa", "United States", 27.95, -82.46, Uncommon),
    city("tangier", "Morocco", 35.76, -5.83, Rare),
    city("tartu", "Estonia", 58.38, 26.72, Rare),
    city("tashkent", "Uzbekistan", 41.30, 69.24, Uncommon),
    city("tbilisi", "Georgia", 41.72, 44.79, Uncommon),
    city("tehran", "Iran", 35.69, 51.39, Common),
    city("tel-aviv", "Israel", 32.09, 34.78, Common),
    city("thessaloniki", "Greece", 40.64, 22.94, Uncommon),
    city("tirana", "Albania", 41.33, 19.82, Uncommon),
    city("tokyo", "Japan", 35.68, 139.69, Common),
    city("toledo", "Spain", 39.86, -4.02, Rare),
    city("toronto", "Canada", 43.65, -79.38, Common),
    city("toulouse", "France", 43.60, 1.44, Common),
    city("trieste", "Italy", 45.65, 13.78, Uncommon),
    city("tromso", "Norway", 69.65, 18.96, Legendary),
    city("tucson", "United States", 32.22, -110.97, Uncommon),
    city("tunis", "Tunisia", 36.81, 10.18, Uncommon),
    city("turin", "Italy", 45.07, 7.69, Common),
    city("turku", "Finland", 60.45, 22.27, Uncommon),
    city("ulaanbaatar", "Mongolia", 47.89, 106.91, Legendary),
    city("uppsala", "Sweden", 59.86, 17.64, Uncommon),
    city("utrecht", "Netherlands", 52.09, 5.12, Uncommon),
    city("valencia", "Spain", 39.47, -0.38, Common),
    city("valletta", "Malta", 35.90, 14.51, Rare),
    city("valparaiso", "Chile", -33.05, -71.62, Rare),
    city("vancouver", "Canada", 49.28, -123.12, Common),
    city("venice", "Italy", 45.44, 12.32, Common),
    city("verona", "Italy", 45.44, 10.99, Uncommon),
    city("vienna", "Austria", 48.21, 16.37, Common),
    city("vientiane", "Laos", 17.98, 102.63, Rare),
    city("vilnius", "Lithuania", 54.69, 25.28, Common),
    city("warsaw", "Poland", 52.23, 21.01, Common),
    city("wellington", "New Zealand", -41.29, 174.78, Common),
    city("windhoek", "Namibia", -22.56, 17.08, Rare),
    city("wroclaw", "Poland", 51.11, 17.04, Uncommon),
    city("xian", "China", 34.34, 108.94, Uncommon),
    city("yerevan", "Armenia", 40.18, 44.51, Uncommon),
    city("yokohama", "Japan", 35.44, 139.64, Common),
    city("zagreb", "Croatia", 45.81, 15.98, Common),
    city("zanzibar", "Tanzania", -6.17, 39.20, Legendary),
    city("zurich", "Switzerland", 47.38, 8.54, Common),
];

/// Every city's folder name, in the order of [`ALL`].
pub const CITIES: &[&str] = &[
    "aarhus",
    "abidjan",
    "abu-dhabi",
    "accra",
    "adelaide",
    "agra",
    "algiers",
    "almaty",
    "amman",
    "amsterdam",
    "anchorage",
    "ankara",
    "antwerp",
    "asmara",
    "astana",
    "asuncion",
    "athens",
    "atlanta",
    "auckland",
    "austin",
    "baku",
    "bali",
    "baltimore",
    "bamako",
    "bangalore",
    "bangkok",
    "barcelona",
    "bari",
    "basel",
    "beijing",
    "beirut",
    "belfast",
    "belgrade",
    "bergen",
    "berlin",
    "bern",
    "bilbao",
    "bogota",
    "bologna",
    "bordeaux",
    "boston",
    "brasilia",
    "bratislava",
    "bremen",
    "brisbane",
    "bristol",
    "brno",
    "bruges",
    "brussels",
    "bucharest",
    "budapest",
    "buenos-aires",
    "busan",
    "cairo",
    "calgary",
    "cali",
    "cambridge",
    "canberra",
    "cancun",
    "cape-town",
    "caracas",
    "cardiff",
    "casablanca",
    "chennai",
    "chiang-mai",
    "chicago",
    "christchurch",
    "cologne",
    "colombo",
    "copenhagen",
    "cordoba",
    "cork",
    "cusco",
    "dakar",
    "dallas",
    "da-nang",
    "delft",
    "delhi",
    "denver",
    "detroit",
    "dhaka",
    "doha",
    "dresden",
    "dubai",
    "dublin",
    "dubrovnik",
    "durban",
    "dusseldorf",
    "edinburgh",
    "eindhoven",
    "florence",
    "fukuoka",
    "galway",
    "gdansk",
    "geneva",
    "genoa",
    "ghent",
    "glasgow",
    "gothenburg",
    "granada",
    "graz",
    "guadalajara",
    "hamburg",
    "hanoi",
    "harare",
    "havana",
    "helsinki",
    "hiroshima",
    "ho-chi-minh",
    "hobart",
    "hong-kong",
    "honolulu",
    "houston",
    "hyderabad",
    "innsbruck",
    "istanbul",
    "izmir",
    "jaipur",
    "jakarta",
    "johannesburg",
    "kampala",
    "kanazawa",
    "karachi",
    "kathmandu",
    "kigali",
    "kingston",
    "kobe",
    "krakow",
    "kuala-lumpur",
    "kyiv",
    "kyoto",
    "lagos",
    "la-paz",
    "lausanne",
    "leeds",
    "leipzig",
    "leuven",
    "lille",
    "lima",
    "lisbon",
    "liverpool",
    "ljubljana",
    "lodz",
    "london",
    "los-angeles",
    "luanda",
    "lucerne",
    "luxembourg",
    "lviv",
    "lyon",
    "madison",
    "madrid",
    "malaga",
    "malmo",
    "manchester",
    "manila",
    "maputo",
    "marrakesh",
    "marseille",
    "medellin",
    "melbourne",
    "memphis",
    "mexico-city",
    "miami",
    "milan",
    "minneapolis",
    "minsk",
    "mombasa",
    "monaco",
    "montevideo",
    "montreal",
    "moscow",
    "mumbai",
    "munich",
    "muscat",
    "nagoya",
    "nairobi",
    "nantes",
    "naples",
    "nashville",
    "new-orleans",
    "new-york",
    "nice",
    "nicosia",
    "nuremberg",
    "oakland",
    "oaxaca",
    "odessa",
    "osaka",
    "oslo",
    "ottawa",
    "oulu",
    "oxford",
    "palermo",
    "panama",
    "paris",
    "perth",
    "philadelphia",
    "phoenix",
    "porto",
    "portland",
    "prague",
    "pretoria",
    "puebla",
    "quebec",
    "quito",
    "rabat",
    "reykjavik",
    "riga",
    "rio",
    "riyadh",
    "rome",
    "rotterdam",
    "salvador",
    "salzburg",
    "san-diego",
    "san-francisco",
    "san-jose",
    "santiago",
    "sao-paulo",
    "sapporo",
    "sarajevo",
    "seattle",
    "segovia",
    "sendai",
    "seoul",
    "seville",
    "shanghai",
    "shenzhen",
    "singapore",
    "skopje",
    "sofia",
    "split",
    "stockholm",
    "strasbourg",
    "stuttgart",
    "suva",
    "sydney",
    "taipei",
    "tallinn",
    "tampa",
    "tangier",
    "tartu",
    "tashkent",
    "tbilisi",
    "tehran",
    "tel-aviv",
    "thessaloniki",
    "tirana",
    "tokyo",
    "toledo",
    "toronto",
    "toulouse",
    "trieste",
    "tromso",
    "tucson",
    "tunis",
    "turin",
    "turku",
    "ulaanbaatar",
    "uppsala",
    "utrecht",
    "valencia",
    "valletta",
    "valparaiso",
    "vancouver",
    "venice",
    "verona",
    "vienna",
    "vientiane",
    "vilnius",
    "warsaw",
    "wellington",
    "windhoek",
    "wroclaw",
    "xian",
    "yerevan",
    "yokohama",
    "zagreb",
    "zanzibar",
    "zurich",
];

/// The tiers with their draw weights (out of 100).
pub const TIER_WEIGHTS: &[(CityTier, u32)] =
    &[(Common, 70), (Uncommon, 20), (Rare, 8), (Legendary, 2)];

/// A city by folder name; `-vN` suffixes are ignored (`paris-v2` → Paris).
pub fn find(dir_name: &str) -> Option<&'static City> {
    let base = base_name(dir_name);
    ALL.iter().find(|c| c.name == base)
}

/// `paris-v2` → `paris`.
pub fn base_name(dir_name: &str) -> &str {
    match dir_name.rsplit_once("-v") {
        Some((b, n)) if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) => b,
        _ => dir_name,
    }
}

/// A free city: a tier by weight (among tiers that still have a free
/// city), then a city of it. `None` when every city is taken.
pub fn pick_free(taken: &HashSet<String>, rng: &mut impl Rng) -> Option<&'static str> {
    let free: Vec<&City> = ALL.iter().filter(|c| !taken.contains(c.name)).collect();
    let tiers: Vec<(CityTier, u32)> = TIER_WEIGHTS
        .iter()
        .copied()
        .filter(|(t, _)| free.iter().any(|c| c.tier == *t))
        .collect();
    let total: u32 = tiers.iter().map(|(_, w)| w).sum();
    if total == 0 {
        return None;
    }
    let mut roll = rng.gen_range(0..total);
    let mut tier = tiers[0].0;
    for (t, w) in &tiers {
        if roll < *w {
            tier = *t;
            break;
        }
        roll -= w;
    }
    let pool: Vec<&&City> = free.iter().filter(|c| c.tier == tier).collect();
    pool.choose(rng).map(|c| c.name)
}

/// `cities.visited`: every city a workspace (live or archived) was named
/// after, with how many times.
pub async fn visited(d: &Arc<Daemon>) -> ApiResult<CitiesVisitedResult> {
    let names: Vec<String> = d
        .store
        .read_async(|r| {
            Ok(r.list_workspaces(None)?
                .into_iter()
                .map(|w| w.dir_name)
                .collect())
        })
        .await?;
    Ok(CitiesVisitedResult {
        cities: tally(&names),
    })
}

/// Counts folder names by city, alphabetical; unknown names are skipped.
pub fn tally(dir_names: &[String]) -> Vec<VisitedCity> {
    let mut counts: BTreeMap<&'static str, (&'static City, u32)> = BTreeMap::new();
    for n in dir_names {
        if let Some(c) = find(n) {
            counts.entry(c.name).or_insert((c, 0)).1 += 1;
        }
    }
    counts
        .into_values()
        .map(|(c, count)| VisitedCity {
            name: crate::naming::display_city(c.name),
            country: c.country.to_owned(),
            lat: c.lat,
            lon: c.lon,
            tier: c.tier,
            count,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_least_200_unique_safe_names() {
        assert!(ALL.len() >= 200, "{}", ALL.len());
        let set: HashSet<_> = ALL.iter().map(|c| c.name).collect();
        assert_eq!(set.len(), ALL.len(), "duplicates");
        for c in ALL {
            assert!(
                c.name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'),
                "{}",
                c.name
            );
            assert!(!c.name.starts_with('-') && !c.name.ends_with('-') && !c.name.contains("-v"));
            assert!(
                (-90.0..=90.0).contains(&c.lat) && (-180.0..=180.0).contains(&c.lon),
                "{}",
                c.name
            );
            assert!(!c.country.is_empty());
        }
        assert_eq!(CITIES.len(), ALL.len());
        assert!(CITIES.iter().zip(ALL).all(|(n, c)| *n == c.name));
        for t in [Common, Uncommon, Rare, Legendary] {
            assert!(ALL.iter().any(|c| c.tier == t), "{t:?}");
        }
    }

    #[test]
    fn tiers_are_drawn_by_weight() {
        let mut rng = rand::thread_rng();
        let taken = HashSet::new();
        let mut by_tier: BTreeMap<String, u32> = BTreeMap::new();
        for _ in 0..4000 {
            let n = pick_free(&taken, &mut rng).unwrap();
            *by_tier
                .entry(format!("{:?}", find(n).unwrap().tier))
                .or_default() += 1;
        }
        let common = by_tier["Common"] as f64 / 4000.0;
        assert!((0.62..0.78).contains(&common), "{by_tier:?}");
        assert!(
            by_tier.get("Legendary").copied().unwrap_or(0) < 200,
            "{by_tier:?}"
        );
    }

    #[test]
    fn a_taken_tier_falls_back_to_the_others() {
        let mut rng = rand::thread_rng();
        let taken: HashSet<String> = ALL
            .iter()
            .filter(|c| c.tier != Legendary)
            .map(|c| c.name.to_owned())
            .collect();
        for _ in 0..20 {
            let n = pick_free(&taken, &mut rng).unwrap();
            assert_eq!(find(n).unwrap().tier, Legendary);
        }
        let all: HashSet<String> = ALL.iter().map(|c| c.name.to_owned()).collect();
        assert!(pick_free(&all, &mut rng).is_none());
    }

    #[test]
    fn visited_counts_by_city() {
        let v = tally(&[
            "paris".into(),
            "paris-v2".into(),
            "reykjavik".into(),
            "not-a-city".into(),
        ]);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].name, "Paris");
        assert_eq!(v[0].count, 2);
        assert_eq!(v[0].country, "France");
        assert_eq!(v[1].tier, Legendary);
        assert_eq!(base_name("new-york-v3"), "new-york");
        assert_eq!(base_name("kyiv"), "kyiv");
    }
}
