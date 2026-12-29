//! Login to the game: the LSB login server (net::auth), the lobby (character list, select), then the client's own
//! network thread (client/net.rs) for the zone, as the PoC's test 2 ran it on the console.

use super::Settings;
use crate::client::net::NetHandle;
use crate::net::lobby::{Lobby, Session, Watch};
use crate::net::map::compress::Codec;
use crate::{dat, net};
use anyhow::{Context, Result, bail};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

/// The session, the search server's address (login.search) and the lobby's expansion bits.
pub fn start(game: &Path, s: &Settings) -> Result<(NetHandle, (std::net::Ipv4Addr, u16), u32)> {
    let dll = std::fs::read(dat::ffximain(game)).context("reading FFXiMain.dll")?;
    let codec = Codec::from_ffximain(&dll).context("the packet codec from FFXiMain.dll")?;

    let t = Instant::now();
    use net::auth::{Command, Reply, Request};
    let req = Request { username: &s.user, password: &s.password, ..Default::default() };
    let Reply::LoggedIn { account_id, session_hash, lobby_key, .. } =
        net::auth::send(&s.host, s.auth_port, Command::Login, &req).context("login")?
    else {
        bail!("unexpected reply from the login server");
    };
    log::info!("login: account {account_id} in {:.2?}", t.elapsed());

    let t = Instant::now();
    let content = dat::installed(game);
    let session = Session::Lsb { account_id, hash: session_hash, lobby_key };
    let mut lobby = Lobby::connect(
        &s.host,
        s.view_port,
        s.data_port,
        session,
        &dll,
        &s.version,
        5,
        content,
        Arc::new(Watch::default()),
    )
    .context("lobby")?;
    let chars = lobby.characters()?;
    lobby.worlds()?;
    log::info!("lobby: {} character slot(s) in {:.2?}", chars.len(), t.elapsed());
    let ch = match &s.character {
        Some(name) => chars
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .with_context(|| format!("the account has no character {name}"))?,
        None => chars.iter().find(|c| !c.is_empty_slot()).context("the account has no characters")?,
    }
    .clone();
    let login = lobby.select(&ch)?;
    log::info!("select {}: map server {}:{}", ch.name, login.map.0, login.map.1);
    let (search, expansions) = (login.search, lobby.expansions);
    log::info!("lobby: expansions {expansions:#010x}");
    Ok((crate::client::net::spawn(login, s.user.clone(), codec, false), search, expansions))
}
