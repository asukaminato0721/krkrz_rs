use anyhow::{Context, Result};
use krkrz_assets::{cx::CxEncryption, media::Audio, sli::LoopInfo, storage::Storage, text};
use krkrz_core::Limits;
use krkrz_runtime::audio::SoundStream;
use std::{path::Path, sync::Arc};

#[test]
#[ignore = "requires the installed Otome Domain game and KRKRZ_PROJECT_DIR"]
fn original_title_accepts_new_game_input() -> Result<()> {
    use krkrz_runtime::{InputEvent, Session};
    use krkrz_tjs::Value;
    fn click(session: &mut Session, window: &Value, x: i32, y: i32) -> Result<()> {
        // Match the native host's move/down/click/up event sequence.
        for event in [
            InputEvent::PointerMove { x, y, shift: 0 },
            InputEvent::PointerDown {
                x,
                y,
                button: 0,
                shift: 8,
            },
            InputEvent::Click { x, y },
            InputEvent::PointerUp {
                x,
                y,
                button: 0,
                shift: 0,
            },
        ] {
            session.input(window, event)?;
        }
        Ok(())
    }
    let project = std::env::var_os("KRKRZ_PROJECT_DIR").context("set KRKRZ_PROJECT_DIR")?;
    let saves = tempfile::tempdir()?;
    let mut session = Session::open(
        Path::new(&project),
        Some(saves.path()),
        Some(
            krkrz_assets::cx::CxEncryption::otome_domain()
                .unwrap()
                .into(),
        ),
        100_000_000_000,
    )?;
    session.services.epoch_ms = 0;
    session.startup()?;
    let window = session.evaluate("kag")?;
    let roots = std::slice::from_ref(&window);
    let mut collected = 0;
    for time in (0..=26000).step_by(16) {
        if session.vm.should_collect_garbage() {
            collected += session.collect_garbage(roots)?;
        }
        session
            .tick(time)
            .with_context(|| format!("title tick {time}"))?;
    }
    session.tick(26000)?;
    assert_eq!(
        session.evaluate("kag.currentStorage")?,
        Value::string("title.ks")
    );
    assert_eq!(
        session.evaluate("kag.currentLabel")?,
        Value::string("*wait")
    );
    let title = session.capture_window(&window)?;
    assert_eq!((title.width, title.height), (1280, 720));
    // Use the same event order as the native host, targeting the original
    // title menu's New Game button. No script jump or replacement scenario.
    click(&mut session, &window, 110, 650)?;
    for time in (26016..=41000).step_by(16) {
        if session.vm.should_collect_garbage() {
            collected += session.collect_garbage(roots)?;
        }
        session
            .tick(time)
            .with_context(|| format!("new game tick {time}"))?;
    }
    session.tick(41000)?;
    assert_eq!(
        session.evaluate("kag.currentStorage")?,
        Value::string("start.ks")
    );
    assert_eq!(
        session.evaluate("kag.currentLabel")?,
        Value::string("*envplay")
    );
    assert_eq!(
        session.evaluate("world_object.player.curSceneName")?,
        Value::string("ky01_1.txt*start")
    );
    assert_eq!(
        session.evaluate("world_object.player.curTextId")?,
        Value::Integer(1)
    );
    assert_eq!(
        session.evaluate("kag.inStable && kag.canStore()")?,
        Value::Integer(1)
    );
    let first_text = session.evaluate("world_object.player.curText.text")?;
    assert!(!first_text.text().is_empty());
    let dialogue = session.capture_window(&window)?;
    assert_eq!((dialogue.width, dialogue.height), (1280, 720));
    assert_ne!(dialogue.rgba, title.rgba);

    // Advance the rendered dialogue through input rather than editing player state.
    click(&mut session, &window, 640, 500)?;
    for time in (41016..=44000).step_by(16) {
        if session.vm.should_collect_garbage() {
            collected += session.collect_garbage(roots)?;
        }
        session
            .tick(time)
            .with_context(|| format!("dialogue advance tick {time}"))?;
    }
    session.tick(44000)?;
    assert_eq!(
        session.evaluate("world_object.player.curSceneName")?,
        Value::string("ky01_1.txt*start")
    );
    assert_eq!(
        session.evaluate("world_object.player.curTextId")?,
        Value::Integer(2)
    );
    assert_eq!(
        session.evaluate("kag.inStable && kag.canStore()")?,
        Value::Integer(1)
    );
    let next_text = session.evaluate("world_object.player.curText.text")?;
    assert!(!next_text.text().is_empty());
    assert_ne!(next_text, first_text);
    assert!(
        collected > 10_000,
        "test must exercise transient object collection"
    );
    assert!(session.vm.live_objects() < 100_000);
    assert!(saves.path().join("data_anchor.ksd").is_file());
    Ok(())
}

#[test]
#[ignore = "requires the installed Otome Domain game and KRKRZ_PROJECT_DIR"]
fn original_startup_completes_framework_initialization() -> Result<()> {
    use krkrz_runtime::Session;
    use krkrz_tjs::Value;
    let project = std::env::var_os("KRKRZ_PROJECT_DIR").context("set KRKRZ_PROJECT_DIR")?;
    let saves = tempfile::tempdir()?;
    let mut session = Session::open(
        Path::new(&project),
        Some(saves.path()),
        Some(
            krkrz_assets::cx::CxEncryption::otome_domain()
                .unwrap()
                .into(),
        ),
        2_000_000_000,
    )?;
    session.startup()?;
    assert!(session.budget > 0);
    assert_eq!(session.services.fonts.face_count(), 8);
    assert_eq!(
        session.evaluate("kag instanceof 'KAGWindow'")?,
        Value::Integer(1)
    );
    assert_eq!(
        session.evaluate("kag.fore.base instanceof 'Layer'")?,
        Value::Integer(1)
    );
    for time in (0..=10000).step_by(16) {
        session.tick(time)?;
    }
    session.tick(10000)?;
    assert_eq!(
        session.evaluate("kag.currentStorage")?,
        Value::string("custom.ks")
    );
    let window = session.evaluate("kag")?;
    let frame = session.capture_window(&window)?;
    assert_eq!((frame.width, frame.height), (1280, 720));
    assert!(
        frame
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[..3] != frame.rgba[..3])
    );
    assert_eq!(
        session.evaluate("int(kag.inTransition)")?,
        Value::Integer(0)
    );
    assert!(session.budget > 0);
    Ok(())
}

#[test]
#[ignore = "requires the installed Otome Domain game and KRKRZ_PROJECT_DIR"]
fn embedded_true_type_and_cff_fonts_rasterize_japanese() -> Result<()> {
    let project = std::env::var_os("KRKRZ_PROJECT_DIR").context("set KRKRZ_PROJECT_DIR")?;
    let mut storage = Storage::open(
        Path::new(&project),
        Some(CxEncryption::otome_domain()?.into()),
        Limits::default(),
    )?;
    let mut book = krkrz_runtime::fonts::FontBook::default();
    let names: Vec<_> = storage
        .catalog
        .keys()
        .filter(|name| name.ends_with(".ttf") || name.ends_with(".otf"))
        .cloned()
        .collect();
    assert_eq!(names.len(), 8);
    for name in names {
        assert_eq!(book.add(storage.read(&name)?.to_vec())?, 1, "{name}");
    }
    assert_eq!(book.face_count(), 8);
    for face in [
        "モトヤLシータ゛3等幅",
        "モトヤLマルベリ3等幅",
        "源ノ角ゴシック JP Regular",
        "源ノ角ゴシック JP Heavy",
        // Existing Windows settings contain this unavailable face name.
        "尮僲妏僑僔僢僋B",
    ] {
        let glyph = book.rasterize(face, 'あ', 32.0)?;
        assert!(glyph.coverage.iter().any(|v| *v != 0), "{face}");
        assert!(
            glyph.advance > 0.0 && glyph.width <= 64 && glyph.height <= 64,
            "{face}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires the installed Otome Domain game and KRKRZ_PROJECT_DIR"]
fn bgm_crossfade_is_independent_of_host_buffer_size() -> Result<()> {
    let project = std::env::var_os("KRKRZ_PROJECT_DIR").context("set KRKRZ_PROJECT_DIR")?;
    let mut storage = Storage::open(
        Path::new(&project),
        Some(CxEncryption::otome_domain()?.into()),
        Limits::default(),
    )?;
    let audio = Arc::new(Audio::decode_vorbis(
        &storage.read("bgm/bgm01.ogg")?,
        10_000_000,
    )?);
    let info = LoopInfo::parse(&text::decode(&storage.read("bgm/bgm01.ogg.sli")?)?)?;
    let (from, to) = (info.links[0].from, info.links[0].to);
    let mut whole = SoundStream::new(audio.clone(), info.clone())?;
    whole.seek(from - 1200)?;
    let expected = whole.render(2400)?;
    assert_eq!(whole.position(), to + 1200);
    for size in [1, 257, 4096] {
        let mut split = SoundStream::new(audio.clone(), info.clone())?;
        split.seek(from - 1200)?;
        let mut actual = Vec::new();
        let mut remaining = 2400;
        while remaining > 0 {
            let count = size.min(remaining);
            actual.extend(split.render(count)?.samples);
            remaining -= count;
        }
        assert_eq!(actual, expected.samples);
        assert_eq!(split.position(), whole.position());
    }
    Ok(())
}

/// This tests only the startup-to-framework handoff. The host deliberately stops
/// there; it is not a successful framework or gameplay checkpoint.
#[test]
#[ignore = "requires the installed Otome Domain game and KRKRZ_PROJECT_DIR"]
fn original_startup_reaches_framework_handoff() -> Result<()> {
    use krkrz_tjs::{Host, HostCall, HostTag, Value, Vm, VmAbort, compile, unsupported};
    struct Handoff {
        storage: Option<String>,
    }
    impl Host for Handoff {
        fn call(&mut self, _: &mut Vm, call: HostCall<'_>, _: &mut u64) -> Result<Value> {
            if call.name == "Scripts.execStorage" {
                self.storage = call.args.first().map(Value::text);
                return Err(unsupported("test stopped at framework handoff"));
            }
            anyhow::bail!(
                "unexpected native call during startup handoff test: {}",
                call.name
            )
        }
    }
    let project = std::env::var_os("KRKRZ_PROJECT_DIR").context("set KRKRZ_PROJECT_DIR")?;
    let mut storage = Storage::open(
        Path::new(&project),
        Some(CxEncryption::otome_domain()?.into()),
        Limits::default(),
    )?;
    let source = text::decode(&storage.read("startup.tjs")?)?;
    let program = compile("startup.tjs", &source)?;
    let mut vm = Vm::default();
    vm.bind_namespace("Plugins", HostTag::NONE)?
        .method("link", "Plugins.link")?;
    vm.bind_namespace("Scripts", HostTag::NONE)?
        .method("execStorage", "Scripts.execStorage")?;
    let mut host = Handoff { storage: None };
    let error = vm.execute(&program, &mut host, &mut 10_000).unwrap_err();
    assert!(error.downcast_ref::<VmAbort>().is_some(), "{error:#}");
    assert_eq!(host.storage.as_deref(), Some("system/Initialize.tjs"));
    Ok(())
}

#[test]
#[ignore = "requires the installed Otome Domain game and KRKRZ_PROJECT_DIR"]
fn native_sound_reads_archive_pcm_and_sli() -> Result<()> {
    use krkrz_runtime::Session;
    use krkrz_tjs::Value;
    let project = std::env::var_os("KRKRZ_PROJECT_DIR").context("set KRKRZ_PROJECT_DIR")?;
    let saves = tempfile::tempdir()?;
    let mut session = Session::open(
        Path::new(&project),
        Some(saves.path()),
        Some(
            krkrz_assets::cx::CxEncryption::otome_domain()
                .unwrap()
                .into(),
        ),
        10_000,
    )?;
    session
        .evaluate(r#"Scripts.exec('var w=new WaveSoundBuffer(null); w.open("bgm/bgm01.ogg");')"#)?;
    let sound = session.evaluate("w")?;
    assert_eq!(session.evaluate("w.frequency")?, Value::Integer(44_100));
    let audio = Arc::new(Audio::decode_vorbis(
        &session.services.storage.read("bgm/bgm01.ogg")?,
        10_000_000,
    )?);
    let info = LoopInfo::parse(&text::decode(
        &session.services.storage.read("bgm/bgm01.ogg.sli")?,
    )?)?;
    let (from, to) = (info.links[0].from, info.links[0].to);
    let mut expected = SoundStream::new(audio, info)?;
    expected.seek(from - 1200)?;
    session.evaluate(&format!("w.samplePosition={}", from - 1200))?;
    session.evaluate("w.play()")?;
    assert_eq!(
        session.render_sound_source(&sound, 2400)?,
        expected.render(2400)?
    );
    assert_eq!(
        session.evaluate("w.samplePosition")?,
        Value::Integer((to + 1200) as i64)
    );
    Ok(())
}

#[test]
#[ignore = "requires the installed Otome Domain game and KRKRZ_PROJECT_DIR"]
fn original_storage_data_reads_binary_scenario() -> Result<()> {
    use krkrz_assets::psb::{Document, Value as Psb};
    use krkrz_runtime::Session;
    use krkrz_tjs::Value;
    let project = std::env::var_os("KRKRZ_PROJECT_DIR").context("set KRKRZ_PROJECT_DIR")?;
    let saves = tempfile::tempdir()?;
    let mut session = Session::open(
        Path::new(&project),
        Some(saves.path()),
        Some(
            krkrz_assets::cx::CxEncryption::otome_domain()
                .unwrap()
                .into(),
        ),
        1_000_000,
    )?;
    session.evaluate("Plugins.link('psbfile.dll')")?;
    session.evaluate("Plugins.link('ScriptsEx.dll')")?;
    session.execute_storage("system/storagedata.tjs")?;
    let Psb::Object(root) =
        Document::parse(&session.services.storage.read("scn/ra01_0.txt.scn")?)?.root
    else {
        anyhow::bail!("scenario root is not a dictionary");
    };
    let Psb::List(scenes) = &root["scenes"] else {
        anyhow::bail!("scenario scenes is not an array");
    };
    session.evaluate(r#"Scripts.exec('var scenario=new StorageData("ra01_0.txt","scn/");')"#)?;
    assert_eq!(
        session.evaluate("scenario.getScenes().count")?,
        Value::Integer(scenes.len() as i64)
    );
    let Psb::Object(first) = &scenes[0] else {
        anyhow::bail!("first scene is not a dictionary");
    };
    let Psb::String(label) = &first["label"] else {
        anyhow::bail!("first scene has no label");
    };
    let Psb::List(texts) = &first["texts"] else {
        anyhow::bail!("first scene has no text array");
    };
    assert_eq!(
        session.evaluate("scenario.findScene('').label")?,
        Value::string(label)
    );
    assert_eq!(
        session.evaluate("scenario.getScenes()[0].textCount")?,
        Value::Integer(texts.len() as i64)
    );
    Ok(())
}

#[test]
#[ignore = "requires the installed Otome Domain game and KRKRZ_PROJECT_DIR"]
fn original_text_render_wrapper_uses_native_layout() -> Result<()> {
    use krkrz_runtime::Session;
    use krkrz_tjs::Value;
    let project = std::env::var_os("KRKRZ_PROJECT_DIR").context("set KRKRZ_PROJECT_DIR")?;
    let saves = tempfile::tempdir()?;
    let mut session = Session::open(
        Path::new(&project),
        Some(saves.path()),
        Some(
            krkrz_assets::cx::CxEncryption::otome_domain()
                .unwrap()
                .into(),
        ),
        100_000,
    )?;
    session.execute_storage("system/textrender.tjs")?;
    // Fixed metrics isolate the unchanged wrapper/native interface. This does
    // not validate fonts, glyph pixels, or presentation of the game's dialogue.
    session.evaluate(r#"Scripts.exec('var renderer=new TextRender();var font=%[getTextWidth:function(s){return s.length*10;}];renderer.render(25,200,font,"ABC");')"#)?;
    assert_eq!(session.evaluate("renderer.renderCount")?, Value::Integer(3));
    assert_eq!(session.evaluate("renderer.renderLines")?, Value::Integer(2));
    assert_eq!(
        session.evaluate("renderer.renderText")?,
        Value::string("AB\nC\n")
    );
    assert_eq!(
        session.evaluate("renderer.getCharacters(0,0)[2].y")?,
        Value::Real(30.0)
    );
    Ok(())
}

#[test]
#[ignore = "requires the installed Otome Domain game and KRKRZ_PROJECT_DIR"]
fn original_voice_track_constructs_with_phase_vocoder() -> Result<()> {
    use krkrz_runtime::Session;
    use krkrz_tjs::Value;
    let project = std::env::var_os("KRKRZ_PROJECT_DIR").context("set KRKRZ_PROJECT_DIR")?;
    let saves = tempfile::tempdir()?;
    let mut session = Session::open(
        Path::new(&project),
        Some(saves.path()),
        Some(
            krkrz_assets::cx::CxEncryption::otome_domain()
                .unwrap()
                .into(),
        ),
        100_000,
    )?;
    session.evaluate("Plugins.link('getSample.dll')")?;
    session.execute_storage("system/voice.tjs")?;
    session.evaluate("Scripts.exec('global.voice=new VoiceSoundBuffer(%[],0);')")?;
    assert_eq!(session.evaluate("voice.status")?, Value::string("unload"));
    assert_eq!(
        session.evaluate("voice.vocoder.window")?,
        Value::Integer(256)
    );
    assert_eq!(session.evaluate("voice.filters.count")?, Value::Integer(0));
    session.evaluate("invalidate voice")?;
    Ok(())
}
