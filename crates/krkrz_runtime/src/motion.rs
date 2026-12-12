//! Native M2 Motion resource management and script-driven 2D playback.
mod binding;
mod model;
mod raster;
pub(crate) use binding::State;

use anyhow::Result;
use krkrz_tjs::{Value, Vm};

pub(crate) fn register(vm: &mut Vm) -> Result<()> {
    let tag = crate::NativeDomain::Motion.tag();
    let motion = {
        let mut binding = vm.register_class("Motion", tag)?;
        binding.static_value("PlayFlagForce", Value::Integer(1))?;
        binding.value()
    };
    for (name, methods) in [
        (
            "ResourceManager",
            &[
                "ResourceManager",
                "finalize",
                "load",
                "unload",
                "unloadAll",
                "clearCache",
            ][..],
        ),
        (
            "Player",
            &[
                "Player",
                "finalize",
                "setCoord",
                "setZoom",
                "stop",
                "play",
                "clear",
                "progress",
                "frameProgress",
                "draw",
                "getLayerNames",
            ][..],
        ),
    ] {
        let class = {
            let mut binding = vm.new_class(
                name,
                tag,
                &format!("{name}.@initialize"),
                &format!("{name}.@invalidate"),
            )?;
            for method in methods {
                binding.method(method, &format!("{name}.{method}"))?;
            }
            if name == "Player" {
                for property in [
                    "resourceManager",
                    "chara",
                    "motion",
                    "stealthChara",
                    "stealthMotion",
                    "tickCount",
                    "frameTickCount",
                    "frameLastTime",
                    "frameLoopTime",
                    "playing",
                    "allplaying",
                    "hasCamera",
                    "syncWaiting",
                    "speed",
                    "x",
                    "y",
                    "left",
                    "top",
                    "zoomX",
                    "zoomY",
                    "angleDeg",
                    "angleRad",
                    "opacity",
                ] {
                    let readonly = matches!(
                        property,
                        "resourceManager"
                            | "frameLastTime"
                            | "frameLoopTime"
                            | "playing"
                            | "allplaying"
                            | "hasCamera"
                            | "syncWaiting"
                    );
                    binding.property(
                        property,
                        Some(&format!("{name}.get:{property}")),
                        (!readonly)
                            .then(|| format!("{name}.set:{property}"))
                            .as_deref(),
                    )?;
                }
            }
            binding.value()
        };
        vm.bind_native(&motion, tag)?.static_value(name, class)?;
    }
    Ok(())
}
