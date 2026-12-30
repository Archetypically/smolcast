//! Weather (plan §17, decision 046): what to ask Open-Meteo, how to read its
//! answers, when a forecast is due, and how to word it.
//!
//! Windows-free and host-testable. The Windows side (`win/weather.rs`) does
//! the HTTP. Nothing here runs until the user adds a city.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::config::WeatherConfig;
use super::web::encode;

/// The provider's site. Its licence asks for a link beside its data.
pub const PROVIDER_URL: &str = "https://open-meteo.com/";
pub const PROVIDER_CREDIT: &str = "Weather data by Open-Meteo.com";

/// A forecast this old is refreshed on the next summon.
const FRESH: Duration = Duration::from_secs(15 * 60);
/// Attempts are at least this far apart, so an offline PC does not ask on
/// every summon.
const RETRY: Duration = Duration::from_secs(2 * 60);
/// A current reading older than this gives way to the forecast for the hour.
const READING_MS: i64 = 60 * 60 * 1000;
/// Hours and days asked for: more than are shown, so a cached forecast
/// still has something ahead of it after a day offline.
const HOURS_AHEAD: u32 = 48;
const DAYS_AHEAD: u32 = 7;
/// Hours shown after "Now", and days shown from today.
pub const HOURS_SHOWN: usize = 8;
pub const DAYS_SHOWN: usize = 5;
/// Cities one search lists.
pub const MAX_CITIES: usize = 6;
/// Largest answer accepted. A real one is under 10 KB.
pub const MAX_JSON_BYTES: u64 = 256 * 1024;

const SECS_PER_HOUR: i64 = 60 * 60;
const SECS_PER_DAY: i64 = 24 * SECS_PER_HOUR;

/// The sky as an icon shows it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Sky {
    Clear,
    PartlyCloudy,
    Cloudy,
    Fog,
    Rain,
    Snow,
    Thunder,
}

/// The weather at one time. Temperatures are Celsius and wind is km/h;
/// [`Units`] converts them for display, so changing units needs no request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// Unix seconds.
    pub time: i64,
    pub temperature: f64,
    pub feels_like: f64,
    /// Percent.
    pub humidity: f64,
    pub wind: f64,
    /// WMO weather code.
    pub code: u8,
    pub daylight: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Day {
    /// Days since 1970-01-01, by the city's calendar.
    pub date: i64,
    pub low: f64,
    pub high: f64,
    /// Highest chance of rain or snow in the day, in percent.
    pub rain_chance: Option<f64>,
    pub code: u8,
}

/// A forecast for one city, as kept in `weather.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Forecast {
    /// The coordinates asked for, so a cached forecast is only shown for
    /// the city it belongs to.
    pub latitude: f64,
    pub longitude: f64,
    /// Unix milliseconds.
    pub fetched_ms: i64,
    /// The city's offset from UTC, in seconds.
    pub utc_offset: i64,
    pub current: Reading,
    pub hours: Vec<Reading>,
    pub days: Vec<Day>,
}

impl Forecast {
    pub fn is_for(&self, city: &WeatherConfig) -> bool {
        let same = |a: f64, b: f64| (a - b).abs() < 1e-6;
        same(self.latitude, city.latitude) && same(self.longitude, city.longitude)
    }

    /// The weather now, then the hours ahead. Once the current reading is an
    /// hour old, the forecast for this hour is the better answer; past the
    /// end of the forecast, the last reading is all there is.
    pub fn from_now(&self, now_ms: i64) -> Vec<&Reading> {
        let now = now_ms / 1000;
        let this_hour = || {
            self.hours
                .iter()
                .find(|h| (h.time..h.time + SECS_PER_HOUR).contains(&now))
        };
        let current = if now_ms - self.fetched_ms < READING_MS {
            &self.current
        } else {
            this_hour().unwrap_or(&self.current)
        };
        let ahead = self.hours.iter().filter(|h| h.time > now);
        std::iter::once(current)
            .chain(ahead.take(HOURS_SHOWN))
            .collect()
    }

    /// Today and the days after it, by the city's calendar.
    pub fn days_from(&self, now_ms: i64) -> impl Iterator<Item = &Day> {
        let today = self.today(now_ms);
        self.days
            .iter()
            .filter(move |d| d.date >= today)
            .take(DAYS_SHOWN)
    }

    /// "Today", or the weekday.
    pub fn day_name(&self, day: &Day, now_ms: i64) -> &'static str {
        if day.date == self.today(now_ms) {
            return "Today";
        }
        // 1970-01-01 was a Thursday.
        [
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
            "Monday",
            "Tuesday",
            "Wednesday",
        ][day.date.rem_euclid(7) as usize]
    }

    /// The hour on a clock in the city: "3 PM", or "15:00".
    pub fn hour_label(&self, time: i64, twelve_hour: bool) -> String {
        let seconds = (time + self.utc_offset).rem_euclid(SECS_PER_DAY);
        let (hour, minute) = (seconds / SECS_PER_HOUR, seconds % SECS_PER_HOUR / 60);
        if !twelve_hour {
            return format!("{hour:02}:{minute:02}");
        }
        let half = if hour < 12 { "AM" } else { "PM" };
        let hour = (hour + 11) % 12 + 1;
        // Some offsets are not whole hours.
        if minute == 0 {
            format!("{hour} {half}")
        } else {
            format!("{hour}:{minute:02} {half}")
        }
    }

    fn today(&self, now_ms: i64) -> i64 {
        (now_ms / 1000 + self.utc_offset).div_euclid(SECS_PER_DAY)
    }
}

/// Whether to ask for a forecast now, given when the last one arrived and
/// when one was last asked for. A clock set back counts as due.
pub fn due(now_ms: i64, fetched_ms: Option<i64>, asked_ms: Option<i64>) -> bool {
    let past = |at: Option<i64>, wait: Duration| {
        at.is_none_or(|at| now_ms < at || now_ms - at >= wait.as_millis() as i64)
    };
    past(fetched_ms, FRESH) && past(asked_ms, RETRY)
}

/// How long ago `then_ms` was: "just now", "5 min ago", "3 h ago".
pub fn age(now_ms: i64, then_ms: i64) -> String {
    let minutes = (now_ms - then_ms).max(0) / 60_000;
    match (minutes, minutes / 60, minutes / (60 * 24)) {
        (0, ..) => "just now".into(),
        (m, 0, _) => format!("{m} min ago"),
        (_, h, 0) => format!("{h} h ago"),
        (_, _, 1) => "1 day ago".into(),
        (_, _, d) => format!("{d} days ago"),
    }
}

/// °F with mph, or °C with km/h.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Units {
    Fahrenheit,
    Celsius,
}

impl Units {
    /// A whole-degree temperature: "72°".
    pub fn temperature(self, celsius: f64) -> String {
        let degrees = match self {
            Units::Fahrenheit => celsius * 9.0 / 5.0 + 32.0,
            Units::Celsius => celsius,
        };
        // Through an integer, so -0.4 reads "0°" and not "-0°".
        format!("{}°", degrees.round() as i64)
    }

    pub fn wind(self, kmh: f64) -> String {
        match self {
            Units::Fahrenheit => format!("{} mph", (kmh / 1.609_344).round() as i64),
            Units::Celsius => format!("{} km/h", kmh.round() as i64),
        }
    }
}

/// The icon and the words for a WMO weather code.
pub fn condition(code: u8) -> (Sky, &'static str) {
    match code {
        0 => (Sky::Clear, "Clear"),
        1 => (Sky::Clear, "Mostly clear"),
        2 => (Sky::PartlyCloudy, "Partly cloudy"),
        3 => (Sky::Cloudy, "Overcast"),
        45 | 48 => (Sky::Fog, "Fog"),
        51 | 53 | 55 => (Sky::Rain, "Drizzle"),
        56 | 57 => (Sky::Rain, "Freezing drizzle"),
        61 => (Sky::Rain, "Light rain"),
        63 => (Sky::Rain, "Rain"),
        65 => (Sky::Rain, "Heavy rain"),
        66 | 67 => (Sky::Rain, "Freezing rain"),
        71 => (Sky::Snow, "Light snow"),
        73 => (Sky::Snow, "Snow"),
        75 => (Sky::Snow, "Heavy snow"),
        77 => (Sky::Snow, "Snow grains"),
        80 | 81 => (Sky::Rain, "Showers"),
        82 => (Sky::Rain, "Heavy showers"),
        85 | 86 => (Sky::Snow, "Snow showers"),
        95 | 97 => (Sky::Thunder, "Thunderstorm"),
        96 | 99 => (Sky::Thunder, "Thunderstorm with hail"),
        _ => (Sky::Cloudy, "Unknown"),
    }
}

// ---------------------------------------------------------------------------
// Open-Meteo

/// A city from the search.
#[derive(Clone, Debug, PartialEq)]
pub struct City {
    pub name: String,
    /// What tells it from others of its name: "Massachusetts, United States".
    pub region: String,
    pub latitude: f64,
    pub longitude: f64,
}

pub fn city_search_url(query: &str) -> String {
    format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count={MAX_CITIES}&language=en&format=json",
        encode(query.trim())
    )
}

/// Read a city search's answer; no matches is an empty list.
pub fn parse_cities(json: &[u8]) -> Result<Vec<City>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Answer {
        /// Left out when nothing matched.
        #[serde(default)]
        results: Vec<Match>,
    }
    #[derive(Deserialize)]
    struct Match {
        name: String,
        latitude: f64,
        longitude: f64,
        admin1: Option<String>,
        country: Option<String>,
    }
    let answer: Answer = serde_json::from_slice(json)?;
    Ok(answer
        .results
        .into_iter()
        .map(|m| {
            let region: Vec<String> = [m.admin1, m.country]
                .into_iter()
                .flatten()
                .filter(|part| *part != m.name)
                .collect();
            City {
                region: region.join(", "),
                name: m.name,
                latitude: m.latitude,
                longitude: m.longitude,
            }
        })
        .collect())
}

pub fn forecast_url(latitude: f64, longitude: f64) -> String {
    const READING: &str = "temperature_2m,apparent_temperature,relative_humidity_2m,wind_speed_10m,weather_code,is_day";
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={latitude}&longitude={longitude}\
         &current={READING}&hourly={READING}\
         &daily=weather_code,temperature_2m_min,temperature_2m_max,precipitation_probability_max\
         &timezone=auto&timeformat=unixtime&forecast_hours={HOURS_AHEAD}&forecast_days={DAYS_AHEAD}"
    )
}

/// Read a forecast's answer, fetched for these coordinates at `fetched_ms`.
pub fn parse_forecast(
    json: &[u8],
    latitude: f64,
    longitude: f64,
    fetched_ms: i64,
) -> Result<Forecast, serde_json::Error> {
    #[derive(Deserialize)]
    struct Answer {
        utc_offset_seconds: i64,
        current: Current,
        hourly: Hourly,
        daily: Daily,
    }
    #[derive(Deserialize)]
    struct Current {
        time: i64,
        temperature_2m: f64,
        apparent_temperature: f64,
        relative_humidity_2m: f64,
        wind_speed_10m: f64,
        weather_code: u8,
        is_day: u8,
    }
    // One column per variable. A model without a value for an hour or a day
    // answers null there, and that row is left out.
    #[derive(Deserialize)]
    struct Hourly {
        time: Vec<i64>,
        temperature_2m: Vec<Option<f64>>,
        apparent_temperature: Vec<Option<f64>>,
        relative_humidity_2m: Vec<Option<f64>>,
        wind_speed_10m: Vec<Option<f64>>,
        weather_code: Vec<Option<u8>>,
        is_day: Vec<Option<u8>>,
    }
    #[derive(Deserialize)]
    struct Daily {
        time: Vec<i64>,
        weather_code: Vec<Option<u8>>,
        temperature_2m_min: Vec<Option<f64>>,
        temperature_2m_max: Vec<Option<f64>>,
        precipitation_probability_max: Vec<Option<f64>>,
    }
    fn at<T: Copy>(column: &[Option<T>], row: usize) -> Option<T> {
        column.get(row).copied().flatten()
    }

    let answer: Answer = serde_json::from_slice(json)?;
    let (current, hourly, daily) = (answer.current, answer.hourly, answer.daily);
    let hour = |(i, &time): (usize, &i64)| {
        Some(Reading {
            time,
            temperature: at(&hourly.temperature_2m, i)?,
            feels_like: at(&hourly.apparent_temperature, i)?,
            humidity: at(&hourly.relative_humidity_2m, i)?,
            wind: at(&hourly.wind_speed_10m, i)?,
            code: at(&hourly.weather_code, i)?,
            daylight: at(&hourly.is_day, i)? != 0,
        })
    };
    let day = |(i, &midnight): (usize, &i64)| {
        Some(Day {
            // Counted from noon: the offset is today's, and a clock change
            // later in the week moves midnight by an hour.
            date: (midnight + answer.utc_offset_seconds + SECS_PER_DAY / 2)
                .div_euclid(SECS_PER_DAY),
            low: at(&daily.temperature_2m_min, i)?,
            high: at(&daily.temperature_2m_max, i)?,
            rain_chance: at(&daily.precipitation_probability_max, i),
            code: at(&daily.weather_code, i)?,
        })
    };
    Ok(Forecast {
        latitude,
        longitude,
        fetched_ms,
        utc_offset: answer.utc_offset_seconds,
        current: Reading {
            time: current.time,
            temperature: current.temperature_2m,
            feels_like: current.apparent_temperature,
            humidity: current.relative_humidity_2m,
            wind: current.wind_speed_10m,
            code: current.weather_code,
            daylight: current.is_day != 0,
        },
        hours: hourly.time.iter().enumerate().filter_map(hour).collect(),
        days: daily.time.iter().enumerate().filter_map(day).collect(),
    })
}
