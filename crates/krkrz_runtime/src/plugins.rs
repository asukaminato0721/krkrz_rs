//! Plugin registration is separate from operation execution. Unimplemented
//! declared methods/accessors reach the host's explicit unsupported-call error.
use crate::{
    NativeDomain, Services, alpha_movie, csv, get_sample, layer_draw, motion, psb_file, text_render,
};
use anyhow::{Context, Result, ensure};
use krkrz_tjs::{HostTag, Value, Vm, unsupported};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Exports {
    methods: Vec<String>,
    properties: Vec<String>,
}

pub(crate) fn declare_class(vm: &mut Vm, name: &str, domain: Option<NativeDomain>) -> Result<()> {
    let exports: BTreeMap<String, Exports> =
        serde_json::from_str(include_str!("../data/native_exports.json"))?;
    let exports = exports
        .get(name)
        .context("missing native export declaration")?;
    if let Some(domain) = domain {
        let mut binding = vm.register_class(name, domain.tag())?;
        for method in &exports.methods {
            binding.method(method, method)?;
        }
        for property in &exports.properties {
            binding.property(
                property,
                Some(&format!("get:{property}")),
                Some(&format!("set:{property}")),
            )?;
        }
    } else {
        let class = {
            let mut binding = vm.new_class(
                name,
                HostTag::NONE,
                &format!("{name}.@initialize"),
                &format!("{name}.@invalidate"),
            )?;
            for method in &exports.methods {
                binding.method(method, &format!("{name}.{method}"))?;
            }
            for property in &exports.properties {
                binding.property(
                    property,
                    Some(&format!("{name}.get:{property}")),
                    Some(&format!("{name}.set:{property}")),
                )?;
            }
            binding.value()
        };
        vm.set_global(name, class);
    }
    Ok(())
}

/// Export names read from the installed standalone plugins. Operations use
/// the normal Layer dispatch, which reports unsupported effects explicitly.
pub(crate) fn layer_effect(vm: &mut Vm, plugin: &str) -> Result<()> {
    let methods: &[&str] = match plugin {
        "layerexalpha.dll" => &[
            "turnAlpha",
            "turnAlpha2",
            "turnAlpha3",
            "AlphaColorBlend",
            "AlphaColorBlend2",
            "AlphaColorRect",
            "turnOutline",
            "AlphaDivide",
            "AlphaAdd",
            "AlphaAdd2",
            "BlackForAlpha",
            "BlackForAlpha2",
            "AlphaBlend",
            "ColorAlphaAdd",
            "ColorVectorEffectAdd",
            "ExtraColorVectorEffectAdd",
            "WhiteToBlueBlurAdd",
            "MaskRect",
            "ExMaskRect",
            "ExMaskRect2",
            "LightForAlpha",
            "LuminanceForAlpha",
            "LevelMaskRect",
            "LevelMaskRect2",
            "MaskImageRideRect",
            "MaskImageRideRect2",
            "MaskImageRideRect3",
            "MaskImageRideRect4",
            "MaskImageRideRect5",
            "MaskImageRideRect7",
            "MaskImageRideRect8",
            "AlphaBorderInnerRect",
            "AlphaBorderImageCoverRect",
            "MaskImageEffectRect",
        ],
        "layerexcolor.dll" => &["TranslucentColorBlend"],
        "layerexraster.dll" => &[
            "copyRaster",
            "copyNotInterpolationRaster",
            "copyInterpolationRaster",
            "copyVerticalRaster",
            "copyVerticalNotInterpolationRaster",
            "copyVerticalInterpolationRaster",
        ],
        "layerexmosaic.dll" => &["AddMosaic"],
        _ => anyhow::bail!("unknown Layer effect plugin: {plugin}"),
    };
    let layer = vm.global("Layer").context("Layer class is missing")?;
    vm.bind_native(&layer, NativeDomain::Layer.tag())?
        .methods(methods)?;
    Ok(())
}

pub(crate) fn layer_save(vm: &mut Vm) -> Result<()> {
    let layer = vm.global("Layer").context("Layer class is missing")?;
    vm.bind_native(&layer, NativeDomain::Layer.tag())?
        .methods(&[
            "saveLayerImagePng",
            "saveLayerImagePngOctet",
            "saveLayerImageTlg5",
            "saveProvinceImage",
            "getCropRect",
            "getCropRectZero",
            "getDiffRect",
            "getDiffPixel",
            "oozeColor",
            "copyBlueToAlpha",
            "isBlank",
            "clearAlpha",
            "getAverageColor",
            "getFingerPrintValue",
            "getShrinkVectorOctet",
        ])?;
    let window = vm.global("Window").context("Window class is missing")?;
    vm.bind_native(&window, NativeDomain::Window.tag())?
        .methods(&[
            "startSaveLayerImage",
            "cancelSaveLayerImage",
            "stopSaveLayerImage",
        ])?;
    let math = vm.global("Math").context("Math class is missing")?;
    vm.bind_native(&math, HostTag::NONE)?
        .method("octetVectorSum", "Math.octetVectorSum")?;
    Ok(())
}

pub(crate) fn packinone(vm: &mut Vm) -> Result<()> {
    // Layer is normally registered as a core class before loading plugins.
    if !vm.has_global("Layer") {
        declare_class(vm, "Layer", Some(NativeDomain::Layer))?;
    }
    for class in ["Process", "TemporaryFiles"] {
        declare_class(vm, class, None)?;
    }
    vm.bind_namespace("Storages", NativeDomain::Storages.tag())?
        .methods(&[
            "changeDirectory",
            "clearStorageCaches",
            "copyFile",
            "copyFileNoNormalize",
            "createDirectory",
            "createDirectoryNoNormalize",
            "deleteFile",
            "dirlist",
            "dirlistEx",
            "exportFile",
            "fstat",
            "getDisplayName",
            "getFileAttributes",
            "getLastModifiedFileTime",
            "getMD5HashString",
            "getTemporaryName",
            "getTime",
            "isExistentDirectory",
            "isExistentStorageNoSearchNoNormalize",
            "moveFile",
            "removeDirectory",
            "resetFileAttributes",
            "searchPath",
            "selectDirectory",
            "setCurrentDirectory",
            "setFileAttributes",
            "setLastModifiedFileTime",
            "setTime",
            "truncateFile",
        ])?
        .rw_properties(&["currentPath"])?;
    vm.bind_namespace("System", NativeDomain::System.tag())?
        .methods(&[
            "addFont",
            "commandExecute",
            "confirm",
            "expandEnvString",
            "getAboutString",
            "readEnvValue",
            "urldecode",
            "urlencode",
            "waitForAppLock",
            "writeEnvValue",
            "writeRegValue",
        ])?;
    for (name, value) in [
        ("READONLY", 1),
        ("HIDDEN", 2),
        ("SYSTEM", 4),
        ("DIRECTORY", 16),
        ("ARCHIVE", 32),
        ("NORMAL", 128),
        ("TEMPORARY", 256),
    ] {
        vm.set_global(&format!("FILE_ATTRIBUTE_{name}"), Value::Integer(value));
    }
    Ok(())
}

impl Services {
    pub(crate) fn plugins_link(
        &mut self,
        vm: &mut Vm,
        spelling: String,
        budget: &mut u64,
    ) -> Result<Value> {
        if self.plugin_names.contains(&spelling) {
            return Ok(Value::Void);
        }
        let path = spelling.replace('\\', "/");
        let file = path.rsplit('/').next().unwrap_or("");
        let result = match file.to_ascii_lowercase().as_str() {
            "packinone.dll" => {
                if !self.loaded_plugins.contains("packinone.dll") {
                    if !self.loaded_plugins.contains("scriptsex.dll") {
                        vm.register_scripts_ex()?;
                    }
                    if !self.loaded_plugins.contains("savestruct.dll") {
                        vm.register_save_struct()?;
                    }
                    if !self.loaded_plugins.contains("csvparser.dll") {
                        csv::register(vm)?;
                    }
                    self.loaded_plugins.extend(
                        ["scriptsex.dll", "savestruct.dll", "csvparser.dll"].map(String::from),
                    );
                    packinone(vm)?;
                    self.loaded_plugins.insert("packinone.dll".into());
                }
                Ok(Value::Void)
            }
            // Built-in Rust decoders / transitions / already-declared Layer exports.
            name @ ("wuvorbis.dll" | "krmovie.dll" | "krflash.dll" | "extrans.dll"
            | "extnagano.dll" | "layereximage.dll" | "kagparser.dll"
            | "kagparserex.dll") => {
                self.loaded_plugins.insert(name.into());
                Ok(Value::Void)
            }
            "layerexsave.dll" => {
                if !self.loaded_plugins.contains("layerexsave.dll") {
                    layer_save(vm)?;
                    self.loaded_plugins.insert("layerexsave.dll".into());
                }
                Ok(Value::Void)
            }
            name @ ("layerexalpha.dll" | "layerexcolor.dll" | "layerexraster.dll"
            | "layerexmosaic.dll") => {
                if !self.loaded_plugins.contains(name) {
                    layer_effect(vm, name)?;
                    self.loaded_plugins.insert(name.into());
                }
                Ok(Value::Void)
            }
            "perspective.dll" => {
                if !self.loaded_plugins.contains("perspective.dll") {
                    let layer = vm.global("Layer").context("Layer class is missing")?;
                    vm.bind_native(&layer, NativeDomain::Layer.tag())?
                        .method("perspectiveCopy", "perspectiveCopy")?;
                    self.loaded_plugins.insert("perspective.dll".into());
                }
                Ok(Value::Void)
            }
            "scriptsex.dll" => {
                if !self.loaded_plugins.contains("scriptsex.dll") {
                    vm.register_scripts_ex()?;
                    self.loaded_plugins.insert("scriptsex.dll".into());
                }
                Ok(Value::Void)
            }
            "csvparser.dll" => {
                if !self.loaded_plugins.contains("csvparser.dll") {
                    csv::register(vm)?;
                    self.loaded_plugins.insert("csvparser.dll".into());
                }
                Ok(Value::Void)
            }
            "savestruct.dll" => {
                if !self.loaded_plugins.contains("savestruct.dll") {
                    vm.register_save_struct()?;
                    self.loaded_plugins.insert("savestruct.dll".into());
                }
                Ok(Value::Void)
            }
            "textrender.dll" => {
                if !self.loaded_plugins.contains("textrender.dll") {
                    text_render::register(vm)?;
                    self.loaded_plugins.insert("textrender.dll".into());
                }
                Ok(Value::Void)
            }
            "win32dialog.dll" => {
                self.dialogs.link(vm, file)?;
                Ok(Value::Void)
            }
            "windowex.dll" => {
                self.link_window_ex(vm, file, budget)?;
                Ok(Value::Void)
            }
            "layeredwindow.dll" => {
                if !self.loaded_plugins.contains("layeredwindow.dll") {
                    vm.bind_global(NativeDomain::Global.tag())
                        .method("layeredwindow", "layeredwindow")?;
                    self.loaded_plugins.insert("layeredwindow.dll".into());
                }
                Ok(Value::Void)
            }
            "menu.dll" => {
                self.menus.relink(vm, file)?;
                Ok(Value::Void)
            }
            "menufocus.dll" => {
                if !self.loaded_plugins.contains("menufocus.dll") {
                    vm.bind_namespace("System", NativeDomain::System.tag())?
                        .method("menuFocus", "menuFocus")?;
                    self.loaded_plugins.insert("menufocus.dll".into());
                }
                Ok(Value::Void)
            }
            "alphamovie.dll" => {
                if !self.alpha_movie_links.contains(file) {
                    alpha_movie::register(vm)?;
                    self.alpha_movie_links.insert(file.into());
                }
                Ok(Value::Void)
            }
            "layerexdraw.dll" => {
                if !self.loaded_plugins.contains("layerexdraw.dll") {
                    self.layer_draw = layer_draw::register(vm, file)?;
                    self.loaded_plugins.insert("layerexdraw.dll".into());
                } else {
                    ensure!(
                        self.layer_draw.link_name == file,
                        "GdiPlus class is already registered under another plugin-name spelling"
                    );
                }
                Ok(Value::Void)
            }
            "psbfile.dll" => {
                if !self.loaded_plugins.contains("psbfile.dll") {
                    psb_file::register(vm)?;
                    self.loaded_plugins.insert("psbfile.dll".into());
                }
                Ok(Value::Void)
            }
            "motionplayer.dll" => {
                if !self.loaded_plugins.contains("motionplayer.dll") {
                    motion::register(vm)?;
                    self.loaded_plugins.insert("motionplayer.dll".into());
                }
                Ok(Value::Void)
            }
            "fftgraph.dll" => {
                if !self.loaded_plugins.contains("fftgraph.dll") {
                    vm.bind_global(NativeDomain::Global.tag())
                        .method("drawFFTGraph", "drawFFTGraph")?;
                    self.loaded_plugins.insert("fftgraph.dll".into());
                }
                Ok(Value::Void)
            }
            "getsample.dll" => {
                if !self.loaded_plugins.contains("getsample.dll") {
                    get_sample::register(vm)?;
                    self.loaded_plugins.insert("getsample.dll".into());
                }
                Ok(Value::Void)
            }
            "ktsndopt.dll" => {
                if !self.loaded_plugins.contains("ktsndopt.dll") {
                    vm.bind_global(NativeDomain::Global.tag()).methods(&[
                        "ktSndOptDlg_Init",
                        "ktSndOptDlg_GetState",
                        "ktSndOptDlg_Final",
                    ])?;
                    self.loaded_plugins.insert("ktsndopt.dll".into());
                }
                Ok(Value::Void)
            }
            _ => Err(unsupported(format!(
                "unsupported Kirikiri native operation: Plugins.link({path})"
            ))),
        };
        if result.is_ok() {
            self.plugin_names.push(spelling);
        }
        result
    }
}
