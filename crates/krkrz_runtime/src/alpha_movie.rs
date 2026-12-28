//! AlphaMovie registration, storage and transport controls. Observed against the
//! installed DLL with synthetic AJPM resources.
//! Pixel reconstruction uses the checked assets decoder. Queued movies remain
//! explicit unsupported calls; frame decoding is synchronous.
use crate::{NativeClass, NativeStore, Services};
use anyhow::{Context, Result, ensure};
use krkrz_assets::amv::Movie;
use krkrz_tjs::{Value, Vm, unsupported};

pub(crate) struct Player {
    movie: Option<Movie>,
    playing: bool,
    looping: bool,
    next_loop: bool,
    preload: i32,
    packet: usize,
    displayed: u32,
    ready: bool,
    position: (i32, i32),
}
impl NativeClass for Player {
    const CLASS: &'static str = "AlphaMovie";
}
impl Default for Player {
    fn default() -> Self {
        Self {
            movie: None,
            playing: true,
            looping: true,
            next_loop: true,
            preload: 5,
            packet: 0,
            displayed: 0,
            ready: false,
            position: (0, 0),
        }
    }
}
define_native_props!(alpha_props for Player {
    custom {
        screenWidth: get(p) Value::Integer(p.movie.as_ref().map_or(0, |m| m.header.width as i64));
        screenHeight: get(p) Value::Integer(p.movie.as_ref().map_or(0, |m| m.header.height as i64));
        numOfFrame: get(p) Value::Integer(p.movie.as_ref().map_or(0, |m| m.header.frame_count as i64));
        FPSRate: get(p) Value::Integer(p.movie.as_ref().map_or(0, |m| m.header.fps_rate as i64));
        FPSScale: get(p) Value::Integer(p.movie.as_ref().map_or(0, |m| m.header.fps_scale as i64));
        Loop("loop"): get(p) p.looping.to_tjs(), set(p, v) p.looping = v.integer()? as i32 != 0;
        nextLoop: get(p) p.next_loop.to_tjs(), set(p, v) p.next_loop = v.integer()? as i32 != 0;
        preloadSamples: get(p) p.preload.to_tjs(), set(p, v) {
            let n = v.integer()? as i32;
            if (1..=30).contains(&n) {
                p.preload = n;
            }
        };
    }
});

pub(crate) fn register(vm: &mut Vm) -> Result<()> {
    let class = {
        let mut binding = vm.new_class(
            "AlphaMovie",
            crate::NativeDomain::AlphaMovie.tag(),
            "@initialize",
            "@invalidate",
        )?;
        binding
            .methods(&[
                "AlphaMovie",
                "finalize",
                "open",
                "clear",
                "showNextImage",
                "isPlaying",
                "play",
                "stop",
                "setPosition",
                "setNextMovieFile",
            ])?
            .rw_properties(&["frame"])?;
        alpha_props::register(&mut binding)?;
        binding.value()
    };
    vm.set_global("AlphaMovie", class);
    Ok(())
}
impl Services {
    pub(crate) fn alpha_movie_call(
        &mut self,
        op_id: u16,
        operation: &str,
        context: &Value,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        let id = NativeStore::<Player>::id(context)?;
        if let Some(value) =
            self.alpha_movies
                .dispatch_props(id, op_id, args, alpha_props::dispatch)?
        {
            return Ok(value);
        }
        if let Some(value) = self.alpha_movies.lifecycle(id, operation) {
            return Ok(value);
        }
        self.alpha_movies.require(id)?;
        if operation == "open" {
            let name = args
                .first()
                .context("AlphaMovie.open requires a storage name")?
                .text();
            let data = self.read_storage(&name)?;
            // A native parse cannot evade the session's execution budget. Every
            // packet needs at least 20 bytes; charge a conservative work bound.
            let charge = (data.len() / 20 + 1) as u64;
            *budget = budget
                .checked_sub(charge)
                .ok_or_else(|| unsupported("AlphaMovie open execution budget exceeded"))?;
            let movie = Movie::parse(data).with_context(|| format!("AlphaMovie.open({name})"))?;
            let player = self.alpha_movies.get_mut(&id).unwrap();
            player.movie = Some(movie);
            player.packet = 0;
            player.displayed = 0;
            player.ready = false;
            return Ok(Value::Void);
        }
        if operation == "showNextImage" {
            let target = args
                .first()
                .context("AlphaMovie.showNextImage requires a Layer")?;
            let Value::Object(target) = target else {
                anyhow::bail!("AlphaMovie.showNextImage requires a Layer");
            };
            let target = target
                .object()
                .context("AlphaMovie.showNextImage requires a non-null Layer")?;
            ensure!(
                self.layers.contains_key(&target),
                "AlphaMovie.showNextImage requires a Layer"
            );
            let player = self.alpha_movies.get_mut(&id).unwrap();
            if !player.playing || !player.ready {
                return Ok(Value::Integer(player.displayed as i64));
            }
            let movie = player
                .movie
                .as_ref()
                .context("AlphaMovie has no open movie")?;
            if movie
                .packets
                .get(player.packet)
                .is_none_or(|p| p.sequence >= movie.header.frame_count)
            {
                if !player.looping {
                    return Ok(Value::Integer(player.displayed as i64));
                }
                player.packet = 0;
            }
            let packet = &movie.packets[player.packet];
            let charge = packet.width as u64 * packet.height as u64 / 64 + 1;
            *budget = budget
                .checked_sub(charge)
                .ok_or_else(|| unsupported("AlphaMovie decode execution budget exceeded"))?;
            if let Some(image) = movie.decode_packet(player.packet)? {
                let available = crate::layer::image_available(&self.layers, target);
                self.layers.get_mut(&target).unwrap().present_alpha_movie(
                    image,
                    player.position.0.saturating_add(packet.left as i32),
                    player.position.1.saturating_add(packet.top as i32),
                    available,
                )?;
            }
            player.displayed = packet.sequence;
            player.packet += 1;
            return Ok(Value::Integer(player.displayed as i64));
        }
        let player = self.alpha_movies.get_mut(&id).unwrap();
        let integer = match operation {
            "AlphaMovie" | "finalize" => return Ok(Value::Void),
            "get:frame" => player.displayed as i64,
            "isPlaying" => player.playing.into(),
            "play" => {
                ensure!(player.movie.is_some(), "AlphaMovie has no open movie");
                player.playing = true;
                player.ready = true;
                return Ok(Value::Void);
            }
            "stop" => {
                player.playing = false;
                return Ok(Value::Void);
            }
            "clear" => {
                // Metadata, transport and configuration are retained.
                player.ready = false;
                return Ok(Value::Void);
            }
            "set:frame" => {
                let frame = args
                    .first()
                    .context("AlphaMovie.frame requires a value")?
                    .integer()? as i32;
                if frame < 0
                    || player
                        .movie
                        .as_ref()
                        .is_none_or(|m| frame as u32 >= m.header.frame_count)
                {
                    return Ok(Value::Void);
                }
                let movie = player.movie.as_ref().unwrap();
                *budget = budget
                    .checked_sub(movie.packets.len() as u64)
                    .ok_or_else(|| unsupported("AlphaMovie seek execution budget exceeded"))?;
                player.packet = movie
                    .packets
                    .iter()
                    .position(|p| p.sequence == frame as u32)
                    .context("AlphaMovie requested frame is absent")?;
                player.displayed = frame as u32;
                return Ok(Value::Void);
            }
            "setPosition" => {
                ensure!(
                    args.len() >= 2,
                    "AlphaMovie.setPosition requires two coordinates"
                );
                player.position = (args[0].integer()? as i32, args[1].integer()? as i32);
                return Ok(Value::Void);
            }
            "setNextMovieFile" if args.is_empty() => {
                anyhow::bail!("AlphaMovie.setNextMovieFile requires a storage name")
            }
            _ => {
                return Err(unsupported(format!(
                    "AlphaMovie.{operation}: operation is not implemented"
                )));
            }
        };
        Ok(Value::Integer(integer))
    }
}

#[cfg(test)]
mod tests {
    use crate::Session;
    #[test]
    fn subclass_invalidation_releases_movie_storage() {
        let project = tempfile::tempdir().unwrap();
        let saves = tempfile::tempdir().unwrap();
        std::fs::write(
            project.path().join("empty.amv"),
            include_bytes!("../tests/fixtures/empty.amv"),
        )
        .unwrap();
        std::fs::write(project.path().join("startup.tjs"), "Plugins.link('AlphaMovie.dll');class A extends AlphaMovie {function A(){super.AlphaMovie();open(System.exePath+'empty.amv');}}var a=new A();invalidate a;").unwrap();
        let mut session = Session::open(project.path(), Some(saves.path()), None, 10_000).unwrap();
        session.startup().unwrap();
        assert!(session.services.alpha_movies.is_empty());
    }
}
