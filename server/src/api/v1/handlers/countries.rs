//! Players' countries: a player sets their own (by hand or from their public Steam profile),
//! staff can set anyone's, and per-country stats come from the points boards.
use crate::{
    controllers::moderation,
    tools::{
        auth::{AdminOrService, SignedIn},
        config::Config,
        error::Result,
        points_cache::{invalidate_points, PointsCache, Scope},
        ratelimit,
    },
};
use actix_web::{get, post, put, web, HttpRequest, HttpResponse, Responder};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use std::collections::HashMap;

#[derive(Deserialize)]
pub struct CountryBody {
    /// countries.id, or null to clear.
    pub country_id: Option<i32>,
    pub reason: Option<String>,
}

/// Sets a player's country (None clears it). Refused for an unknown country.
async fn set_country(pool: &PgPool, profile_number: &str, country_id: Option<i32>) -> Result<Option<HttpResponse>> {
    if let Some(id) = country_id {
        let known: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM countries WHERE id = $1)").bind(id).fetch_one(pool).await?;
        if !known {
            return Ok(Some(HttpResponse::BadRequest().body("No such country.")));
        }
    }
    let res = sqlx::query("UPDATE users SET country_id = $2 WHERE profile_number = $1").bind(profile_number).bind(country_id).execute(pool).await?;
    if res.rows_affected() == 0 {
        return Ok(Some(HttpResponse::NotFound().body("No such player.")));
    }
    // The boards carry each player's country.
    invalidate_points().await;
    Ok(None)
}

/// **PUT** Set your own country (`{ "country_id": 226 }`, or null to clear it). With your name and
/// picture, at most 10 changes a minute per address (each one rebuilds the points boards).
#[put("/user/country")]
async fn my_country(req: HttpRequest, config: web::Data<Config>, user: SignedIn, pool: web::Data<PgPool>, body: web::Json<CountryBody>) -> Result<impl Responder> {
    if let Err(limited) = ratelimit::check(&req, &config, ratelimit::PROFILE_SETTINGS, 10, std::time::Duration::from_secs(60)) {
        return Ok(limited);
    }
    if let Some(refused) = set_country(pool.get_ref(), &user.0.profile_number, body.country_id).await? {
        return Ok(refused);
    }
    Ok(HttpResponse::Ok().json(json!({ "country_id": body.country_id })))
}

#[derive(Deserialize)]
struct SteamSummaries {
    response: SteamPlayers,
}

#[derive(Deserialize)]
struct SteamPlayers {
    players: Vec<SteamPlayer>,
}

#[derive(Deserialize)]
struct SteamPlayer {
    loccountrycode: Option<String>,
}

/// **POST** Set your country from your Steam profile (its public location). Answers
/// `{ "country_id" }`, or 404 when the Steam profile shows no country.
#[post("/user/country/steam")]
async fn my_country_from_steam(req: HttpRequest, user: SignedIn, pool: web::Data<PgPool>, config: web::Data<Config>) -> Result<impl Responder> {
    if let Err(limited) = ratelimit::check(&req, &config, ratelimit::PROFILE_SETTINGS, 10, std::time::Duration::from_secs(60)) {
        return Ok(limited);
    }
    let key = config.steam.api_key.as_str();
    if key.is_empty() || key == "unused" {
        return Ok(HttpResponse::ServiceUnavailable().body("Steam isn't set up on this server."));
    }
    let url = format!("https://api.steampowered.com/ISteamUser/GetPlayerSummaries/v2/?key={key}&steamids={}", user.0.profile_number);
    // The shared client has a timeout; errors are logged without the URL, which holds the API key.
    let code = match crate::tools::helpers::http_client().get(&url).send().await {
        Ok(res) => res.json::<SteamSummaries>().await.ok().and_then(|s| s.response.players.into_iter().next()).and_then(|p| p.loccountrycode),
        Err(e) => {
            log::warn!("steam country: {}", e.without_url());
            return Ok(HttpResponse::BadGateway().body("Couldn't reach Steam."));
        }
    };
    let Some(code) = code else {
        return Ok(HttpResponse::NotFound().body("Your Steam profile doesn't show a country (or it's private)."));
    };
    let id: Option<i32> = sqlx::query_scalar("SELECT id FROM countries WHERE upper(iso) = upper($1)").bind(&code).fetch_optional(pool.get_ref()).await?;
    let Some(id) = id else {
        return Ok(HttpResponse::NotFound().body("Steam's country isn't in the list."));
    };
    if let Some(refused) = set_country(pool.get_ref(), &user.0.profile_number, Some(id)).await? {
        return Ok(refused);
    }
    Ok(HttpResponse::Ok().json(json!({ "country_id": id })))
}

/// **PUT** Moderators and admins: set a player's country (`{ "country_id", "reason" }`); in the audit log.
#[put("/admin/users/{profile_number}/country")]
async fn admin_user_country(auth: AdminOrService, pool: web::Data<PgPool>, profile_number: web::Path<String>, body: web::Json<CountryBody>) -> Result<impl Responder> {
    // Like names and pictures, a player's country is for moderators and admins to change.
    if let AdminOrService::Admin(user) = &auth {
        if !matches!(user.role.as_deref(), Some("moderator" | "admin")) {
            return Ok(HttpResponse::Forbidden().body("Only moderators and admins can change profiles."));
        }
    }
    let before: Option<Option<i32>> = sqlx::query_scalar("SELECT country_id FROM users WHERE profile_number = $1").bind(profile_number.as_str()).fetch_optional(pool.get_ref()).await?;
    let Some(before) = before else {
        return Ok(HttpResponse::NotFound().body("No such player."));
    };
    if let Some(refused) = set_country(pool.get_ref(), &profile_number, body.country_id).await? {
        return Ok(refused);
    }
    moderation::log_admin(
        pool.get_ref(),
        &auth,
        "profile.country",
        "profile",
        &profile_number,
        json!({ "before": before, "country_id": body.country_id, "reason": body.reason }),
    )
    .await?;
    Ok(HttpResponse::Ok().json(json!({ "country_id": body.country_id })))
}

#[derive(Serialize)]
struct TopPlayer {
    profile_number: String,
    user_name: Option<String>,
    avatar: Option<String>,
    points: f32,
}

#[derive(Serialize)]
struct CountryStats {
    country_id: i32,
    /// Players from the country on the board.
    players: usize,
    /// Their points together.
    points: f32,
    /// The country's best players, best first (up to 5).
    top: Vec<TopPlayer>,
}

#[derive(Deserialize)]
pub struct CountriesQuery {
    /// The game (default 1, Portal 2).
    pub game_id: Option<i32>,
    /// "overall" (default) or a chapter `game_mode` of the game: "sp" / "coop" for Portal 2,
    /// "story" / "advanced" for Portal Stories: Mel.
    pub board: Option<String>,
}

/// **GET** Per-country stats from a game's points board (Portal 2's overall by default): how many
/// players each country has on it, their points together, and its best players. Countries with the
/// most players first.
///
/// ## Example endpoints
/// - `/api/v1/countries/stats?board=sp`
/// - `/api/v1/countries/stats?game_id=2&board=story`
#[get("/countries/stats")]
async fn countries_stats(pool: web::Data<PgPool>, points_cache: web::Data<PointsCache>, query: web::Query<CountriesQuery>) -> Result<impl Responder> {
    let game_id = query.game_id.unwrap_or(1);
    let key = query.board.as_deref().unwrap_or("overall");
    // The game's boards as the aggregated pages have them (a chapter's board isn't one of these).
    let mode = match super::game_boards::scope_for(key) {
        Some((mode, None)) => mode,
        _ => return Ok(HttpResponse::NotFound().body("Unknown board.")),
    };
    let modes = [mode.unwrap_or("")];
    let scope = if mode.is_some() { Scope::Modes(&modes) } else { Scope::All };
    let board = points_cache.board(pool.get_ref(), game_id, key, scope).await?;
    let mut by_country: HashMap<i32, CountryStats> = HashMap::new();
    // The board is in points order, so each country's first players are its best.
    for (profile_number, p) in board.points.iter() {
        let Some(country) = p.country_id else { continue };
        let entry = by_country.entry(country).or_insert_with(|| CountryStats { country_id: country, players: 0, points: 0.0, top: Vec::new() });
        entry.players += 1;
        entry.points += p.points;
        if entry.top.len() < 5 {
            entry.top.push(TopPlayer { profile_number: profile_number.clone(), user_name: p.user_name.clone(), avatar: p.avatar.clone(), points: p.points });
        }
    }
    let mut out: Vec<CountryStats> = by_country.into_values().collect();
    out.sort_by(|a, b| b.players.cmp(&a.players).then(b.points.partial_cmp(&a.points).unwrap_or(std::cmp::Ordering::Equal)));
    Ok(HttpResponse::Ok().json(out))
}
