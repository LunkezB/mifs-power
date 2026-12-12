# Optional Gaming Integration: GameMode + Mesa Shader Cache

> **Note:** Strictly optional and 100% **zero-polling** — `gamemoded` invokes `mifs-powerctl` only
> when a game starts and exits.

## 1. Automatic `iGPU Gaming Mode` via `gamemoderun`

On Intel Core Ultra (Meteor Lake-H) laptops where CPU and Intel Arc iGPU share a single sustained
package TDP (`~55 W` on AC on Xiaomi Redmi Book Pro 16 2024), enabling **`iGPU Gaming Mode`** caps
peak CPU boost (`intel_pstate/max_perf_pct = 75`, `EPP = balance_performance`), freeing `5–12 W`
for the Arc iGPU in GPU-bound 3D games.

Install the sample config into `~/.config/gamemode.ini`:

```bash
cp contrib/gamemode/gamemode.ini ~/.config/gamemode.ini
```

Then set your Steam / Lutris / Heroic launch options to:

```text
gamemoderun %command%
```

When the game starts, `mifs-powerd` automatically enables `iGPU Gaming Mode` (and shows the KDE
OSD). When the game exits, `intel_pstate/max_perf_pct` is cleanly restored to `100%`.

*(Tip: For CPU-bound esports titles or emulators like CS2 / Dota 2 / Factorio, omit `gamemoderun`
or toggle `iGPU Gaming Mode` off in the tray so P-cores can hit full 4.5 GHz boost.)*

## 2. Larger Mesa Vulkan/OpenGL Shader Cache (Fewer Stutters)

Mesa's default shader cache cap (`1 GB`) evicts compiled shaders quickly when playing multiple
modern titles. Raise it to `12 GB` for your desktop session:

```bash
mkdir -p ~/.config/environment.d
echo 'MESA_SHADER_CACHE_MAX_SIZE=12G' > ~/.config/environment.d/mesa.conf
```

Log out and back in for the environment variable to apply to Steam and desktop apps.
