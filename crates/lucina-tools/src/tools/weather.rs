//! `weather`: Open-Meteo forecast + geocoding (no key). Default location
//! from config (`LUCINA_DEFAULT_LOCATION_*`, Copenhagen, Denmark).
//!
//! With a commercial Open-Meteo plan, `secrets.toml` maps the setting
//! `weather.api_key` to a secret ref; the key is resolved here, right
//! before each request, and sent as the `apikey` parameter (point the
//! endpoints at `customer-api.open-meteo.com` then). It never appears in
//! the result.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

#[derive(Deserialize, JsonSchema)]
struct Args {
    /// Place name, optionally with country ("Copenhagen", "Roma, Italia"). Omit for the owner's default location.
    location: Option<String>,
    /// Forecast days including today, 1-7 (default 3).
    #[schemars(range(min = 1, max = 7))]
    days: Option<u8>,
}

/// WMO weather code to a short English description.
pub fn wmo(code: i64) -> &'static str {
    match code {
        0 => "clear sky",
        1 => "mainly clear",
        2 => "partly cloudy",
        3 => "overcast",
        45 | 48 => "fog",
        51 | 53 | 55 => "drizzle",
        56 | 57 => "freezing drizzle",
        61 => "light rain",
        63 => "rain",
        65 => "heavy rain",
        66 | 67 => "freezing rain",
        71 => "light snow",
        73 => "snow",
        75 => "heavy snow",
        77 => "snow grains",
        80 => "light showers",
        81 => "showers",
        82 => "violent showers",
        85 | 86 => "snow showers",
        95 => "thunderstorm",
        96 | 99 => "thunderstorm with hail",
        _ => "unknown",
    }
}

struct Place {
    name: String,
    country: Option<String>,
    admin: Option<String>,
    lat: f64,
    lon: f64,
}

/// Open-Meteo could not be reached at all.
fn unreachable_err(service: &'static str, detail: String) -> ToolError {
    ToolError::diag(
        "UPSTREAM_UNAVAILABLE",
        format!("{service} unreachable: {detail}"),
    )
    .with_context(json!({"tool": "weather", "service": service}))
    .with_hint("Open-Meteo cannot be reached from this host: tell the owner the weather could not be read, and do not retry in a loop.")
}

/// Open-Meteo answered with an error status.
fn status_err(service: &'static str, status: u16) -> ToolError {
    ToolError::diag(
        super::http_status_code(status),
        format!("{service} HTTP {status}"),
    )
    .with_context(json!({"tool": "weather", "service": service}))
    .with_hint(if status == 429 {
        "The Open-Meteo rate limit is exhausted: wait before calling weather again."
    } else if status == 401 || status == 403 {
        "The commercial key in `secrets.toml` (`weather.api_key`) is missing or rejected: ask the owner to check it."
    } else {
        "Open-Meteo refused the request: report the weather as unavailable instead of repeating the same call."
    })
}

/// Open-Meteo answered, but not with the JSON it documents.
fn parse_err(service: &'static str, detail: String) -> ToolError {
    ToolError::diag("UPSTREAM_ERROR", format!("{service} response: {detail}"))
        .with_context(json!({"tool": "weather", "service": service}))
        .with_hint(
            "Open-Meteo returned something unreadable: treat this forecast as unavailable for now.",
        )
}

async fn geocode(ctx: &Ctx, query: &str) -> Result<Place, ToolError> {
    let (name, country) = match query.split_once(',') {
        Some((n, c)) => (
            n.trim(),
            Some(c.trim().to_lowercase()).filter(|c| !c.is_empty()),
        ),
        None => (query.trim(), None),
    };
    let url = format!(
        "{}/v1/search",
        ctx.env.endpoints.open_meteo_geocoding.trim_end_matches('/')
    );
    let resp = ctx
        .env
        .http
        .get(url)
        .query(&[
            ("name", name),
            ("count", "10"),
            ("language", "en"),
            ("format", "json"),
        ])
        .send()
        .await
        .map_err(|e| unreachable_err("geocoding", e.without_url().to_string()))?;
    if !resp.status().is_success() {
        return Err(status_err("geocoding", resp.status().as_u16()));
    }
    let v: Value = resp
        .json()
        .await
        .map_err(|e| parse_err("geocoding", e.to_string()))?;
    let results = v["results"].as_array().cloned().unwrap_or_default();
    let matches_country = |r: &Value| {
        country.as_ref().is_none_or(|c| {
            r["country"].as_str().is_some_and(|x| {
                x.to_lowercase().contains(c.as_str()) || c.contains(&x.to_lowercase())
            }) || r["country_code"]
                .as_str()
                .is_some_and(|x| x.eq_ignore_ascii_case(c))
        })
    };
    let r = results
        .iter()
        .find(|r| matches_country(r))
        .or_else(|| results.first())
        .ok_or_else(|| {
            ToolError::diag("NOT_FOUND", format!("no place matches {query:?}"))
                .with_context(json!({"tool": "weather"}))
                .with_received(json!({"location": query}))
                .with_expected("a real place name, optionally with a country: \"Copenhagen\", \"Roma, Italia\"")
                .with_hint("Search the name with the `places` tool, or call weather without `location` to use the owner's home town.")
        })?;
    Ok(Place {
        name: r["name"].as_str().unwrap_or(name).to_owned(),
        country: r["country"].as_str().map(str::to_owned),
        admin: r["admin1"].as_str().map(str::to_owned),
        lat: r["latitude"]
            .as_f64()
            .ok_or_else(|| parse_err("geocoding", "the match carries no latitude".into()))?,
        lon: r["longitude"]
            .as_f64()
            .ok_or_else(|| parse_err("geocoding", "the match carries no longitude".into()))?,
    })
}

pub struct WeatherTool;

#[async_trait::async_trait]
impl Tool for WeatherTool {
    fn name(&self) -> &'static str {
        "weather"
    }
    fn description(&self) -> &'static str {
        "Current weather and a daily forecast (up to 7 days) for a place, from Open-Meteo. Without a location it uses the owner's default location."
    }
    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::None
    }
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Nothing
    }
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: Args = super::args_for("weather", args)?;
        let days = a.days.unwrap_or(3).clamp(1, 7);
        let place = match a
            .location
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(q) => geocode(ctx, q).await?,
            None => {
                let d = &ctx.env.default_location;
                Place {
                    name: d.name.clone(),
                    country: None,
                    admin: None,
                    lat: d.latitude,
                    lon: d.longitude,
                }
            }
        };
        let url = format!(
            "{}/v1/forecast",
            ctx.env.endpoints.open_meteo_forecast.trim_end_matches('/')
        );
        // Resolved right before the call (cached at most 10 minutes), never
        // returned: the value only goes into this request's query.
        let api_key = ctx.secret("weather.api_key", "weather").await?;
        let mut request = ctx
            .env
            .http
            .get(url)
            .query(&[
                ("latitude", place.lat.to_string()),
                ("longitude", place.lon.to_string()),
                ("current", "temperature_2m,apparent_temperature,relative_humidity_2m,precipitation,weather_code,wind_speed_10m".into()),
                ("daily", "weather_code,temperature_2m_max,temperature_2m_min,precipitation_sum,precipitation_probability_max,wind_speed_10m_max,sunrise,sunset".into()),
                ("timezone", "auto".into()),
                ("forecast_days", days.to_string()),
            ]);
        if let Some(key) = &api_key {
            request = request.query(&[("apikey", key.expose_secret())]);
        }
        let resp = request
            .send()
            .await
            .map_err(|e| unreachable_err("forecast", e.without_url().to_string()))?;
        if !resp.status().is_success() {
            return Err(status_err("forecast", resp.status().as_u16()));
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|e| parse_err("forecast", e.to_string()))?;
        let cur = &v["current"];
        let d = &v["daily"];
        let n = d["time"].as_array().map(Vec::len).unwrap_or(0);
        let daily: Vec<Value> = (0..n)
            .map(|i| {
                json!({
                    "date": d["time"][i],
                    "conditions": wmo(d["weather_code"][i].as_i64().unwrap_or(-1)),
                    "tempMaxC": d["temperature_2m_max"][i],
                    "tempMinC": d["temperature_2m_min"][i],
                    "precipitationMm": d["precipitation_sum"][i],
                    "precipitationProbability": d["precipitation_probability_max"][i],
                    "windMaxKmh": d["wind_speed_10m_max"][i],
                    "sunrise": d["sunrise"][i],
                    "sunset": d["sunset"][i],
                })
            })
            .collect();
        Ok(json!({
            "location": {"name": place.name, "region": place.admin, "country": place.country, "latitude": place.lat, "longitude": place.lon, "timezone": v["timezone"]},
            "current": {
                "time": cur["time"],
                "conditions": wmo(cur["weather_code"].as_i64().unwrap_or(-1)),
                "temperatureC": cur["temperature_2m"],
                "feelsLikeC": cur["apparent_temperature"],
                "humidity": cur["relative_humidity_2m"],
                "precipitationMm": cur["precipitation"],
                "windKmh": cur["wind_speed_10m"],
            },
            "daily": daily,
            "source": "Open-Meteo",
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_failures_carry_code_expected_and_hint() {
        let down = unreachable_err("forecast", "Connection refused (os error 111)".into());
        assert!(
            down.0
                .starts_with("[UPSTREAM_UNAVAILABLE] forecast unreachable: Connection refused"),
            "{down}"
        );
        assert_eq!(
            down.to_json()["context"],
            json!({"tool": "weather", "service": "forecast"})
        );
        assert!(
            down.hint().unwrap_or_default().contains("do not retry"),
            "{}",
            down.hint().unwrap_or_default()
        );

        let limited = status_err("geocoding", 429);
        assert_eq!(limited.code(), "RATE_LIMITED");
        assert!(
            limited
                .0
                .contains("hint: The Open-Meteo rate limit is exhausted"),
            "{limited}"
        );

        let denied = status_err("forecast", 401);
        assert_eq!(denied.code(), "AUTH_REQUIRED");
        assert!(denied.0.contains("weather.api_key"), "{denied}");

        let junk = parse_err("forecast", "expected value at line 1".into());
        assert_eq!(junk.code(), "UPSTREAM_ERROR");
        assert!(junk.0.contains("hint:"), "{junk}");
    }
}
