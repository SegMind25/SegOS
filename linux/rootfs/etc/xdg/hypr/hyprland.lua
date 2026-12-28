-- Hyprland as SegOS sets it up. Your own: copy this file to
-- ~/.config/hypr/hyprland.lua and change it there.
-- Super is the Windows key.

hl.monitor({ output = "", mode = "preferred", position = "auto", scale = "auto" })

hl.on("hyprland.start", function()
    hl.exec_cmd("/usr/lib/segos/around")
end)

hl.config({
    general = {
        gaps_in = 4,
        gaps_out = 8,
        border_size = 2,
        col = { active_border = "rgba(7aa2f7ee)", inactive_border = "rgba(414868aa)" },
        resize_on_border = true,
        layout = "dwindle",
    },
    -- (Blur and shadows cost a small graphics chip much of its time.)
    decoration = {
        rounding = 6,
        shadow = { enabled = false },
        blur = { enabled = false },
    },
    animations = { enabled = true },
    input = {
        -- The layouts chosen in SegOS's settings.
        kb_layout = os.getenv("XKB_DEFAULT_LAYOUT") or "us",
        kb_options = os.getenv("XKB_DEFAULT_OPTIONS") or "",
        follow_mouse = 1,
        touchpad = { natural_scroll = true },
    },
    misc = { disable_hyprland_logo = true, force_default_wallpaper = 0 },
})

-- Programs
local function run(keys, command)
    hl.bind(keys, hl.dsp.exec_cmd(command))
end
run("SUPER + T", "kitty")
run("SUPER + RETURN", "kitty")
run("SUPER + D", "fuzzel")
run("SUPER + E", "segos-files")
run("SUPER + L", "swaylock -c 1a1b26")
run("SUPER + SHIFT + E", "/usr/lib/segos/leave")
run("Print", "mkdir -p ~/Pictures && grim ~/Pictures/$(date +%F-%H%M%S).png")

-- Windows
hl.bind("SUPER + Q", hl.dsp.window.close())
hl.bind("SUPER + F", hl.dsp.window.fullscreen())
hl.bind("SUPER + V", hl.dsp.window.float({ action = "toggle" }))
-- (M puts a window away, SHIFT + M shows those that are.)
hl.bind("SUPER + M", hl.dsp.window.move({ workspace = "special:away", follow = false }))
hl.bind("SUPER + SHIFT + M", hl.dsp.workspace.toggle_special("away"))
for _, way in ipairs({ "left", "right", "up", "down" }) do
    hl.bind("SUPER + " .. way, hl.dsp.focus({ direction = way }))
    hl.bind("SUPER + SHIFT + " .. way, hl.dsp.window.move({ direction = way }))
end
for i = 1, 10 do
    hl.bind("SUPER + " .. i % 10, hl.dsp.focus({ workspace = i }))
    hl.bind("SUPER + SHIFT + " .. i % 10, hl.dsp.window.move({ workspace = i }))
end
hl.bind("SUPER + mouse:272", hl.dsp.window.drag(), { mouse = true })
hl.bind("SUPER + mouse:273", hl.dsp.window.resize(), { mouse = true })
hl.gesture({ fingers = 3, direction = "horizontal", action = "workspace" })

-- The keyboard's keys for sound and light
local held = { locked = true, repeating = true }
hl.bind("XF86AudioRaiseVolume", hl.dsp.exec_cmd("wpctl set-volume -l 1 @DEFAULT_AUDIO_SINK@ 5%+"), held)
hl.bind("XF86AudioLowerVolume", hl.dsp.exec_cmd("wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-"), held)
hl.bind("XF86AudioMute", hl.dsp.exec_cmd("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle"), { locked = true })
hl.bind("XF86AudioMicMute", hl.dsp.exec_cmd("wpctl set-mute @DEFAULT_AUDIO_SOURCE@ toggle"), { locked = true })
hl.bind("XF86AudioPlay", hl.dsp.exec_cmd("playerctl play-pause"), { locked = true })
hl.bind("XF86AudioNext", hl.dsp.exec_cmd("playerctl next"), { locked = true })
hl.bind("XF86AudioPrev", hl.dsp.exec_cmd("playerctl previous"), { locked = true })
hl.bind("XF86MonBrightnessUp", hl.dsp.exec_cmd("brightnessctl set 5%+"), held)
hl.bind("XF86MonBrightnessDown", hl.dsp.exec_cmd("brightnessctl set 5%-"), held)
