// SPDX-License-Identifier: AGPL-3.0-or-later

/// Two synthetic, positioned cues for a two-second 64×48 video.
pub const EXAMPLE: &str = r"[Script Info]
ScriptType: v4.00+
PlayResX: 64
PlayResY: 48
LayoutResX: 64
LayoutResY: 48
WrapStyle: 2
ScaledBorderAndShadow: yes
YCbCr Matrix: TV.709

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Red,GMS Mono 8,16,&H000000FF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,7,0,0,0,1
Style: Blue,GMS Mono 8,8,&H00FF0000,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,7,0,0,0,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.25,0:00:01.25,Red,,0,0,0,,{\pos(8,6)}L
Dialogue: 0,0:00:00.50,0:00:01.50,Blue,,0,0,0,,{\pos(44,30)}A
";
