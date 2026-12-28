use anyhow::{anyhow, Context};
use clap::builder::ValueParser;
use clap::{Parser, ValueEnum, ValueHint};
use clap_complete::{generate as generate_completion, shells, Generator as CompletionGenerator};
use config::{wezterm_version, ConfigHandle};
use mux::Mux;
use std::ffi::OsString;
use std::io::{Read, Write};
use termwiz::caps::Capabilities;
use termwiz::escape::esc::{Esc, EscCode};
use termwiz::escape::OneBased;
use termwiz::input::{InputEvent, KeyCode, KeyEvent, Modifiers};
use termwiz::surface::change::Change;
use termwiz::surface::Position;
use termwiz::terminal::{ScreenSize, Terminal};
use umask::UmaskSaver;
use wezterm_gui_subcommands::*;

mod asciicast;
mod cli;
mod config_check;
mod host;
mod plugin;
mod skill;
#[cfg(feature = "tailnet")]
mod tailnet;
#[cfg(feature = "tailnet")]
mod wireguard;

//    let message = "; ❤ 😍🤢\n\x1b[91;mw00t\n\x1b[37;104;m bleet\x1b[0;m.";

#[derive(Debug, Parser)]
#[command(
    name = "thinkterm",
    about = "ThinkTerm - a workspace-first terminal\nhttps://github.com/RoversX/thinkterm",
    version = wezterm_version()
)]
pub struct Opt {
    /// Skip loading the ThinkTerm configuration
    #[arg(long, short = 'n')]
    skip_config: bool,

    /// Specify the configuration file to use, overrides the normal
    /// configuration file resolution
    #[arg(
        long,
        value_parser,
        conflicts_with = "skip_config",
        value_hint=ValueHint::FilePath
    )]
    config_file: Option<OsString>,

    /// Override specific configuration values
    #[arg(
        long = "config",
        name = "name=value",
        value_parser=ValueParser::new(name_equals_value),
        number_of_values = 1)]
    config_override: Vec<(String, String)>,

    #[command(subcommand)]
    cmd: Option<SubCommand>,
}

#[derive(Debug, Clone, ValueEnum)]
enum Shell {
    Bash,
    Elvish,
    Fish,
    PowerShell,
    Zsh,
    Fig,
}

impl CompletionGenerator for Shell {
    fn file_name(&self, name: &str) -> String {
        match self {
            Shell::Bash => shells::Bash.file_name(name),
            Shell::Elvish => shells::Elvish.file_name(name),
            Shell::Fish => shells::Fish.file_name(name),
            Shell::PowerShell => shells::PowerShell.file_name(name),
            Shell::Zsh => shells::Zsh.file_name(name),
            Shell::Fig => clap_complete_fig::Fig.file_name(name),
        }
    }

    fn generate(&self, cmd: &clap::Command, buf: &mut dyn std::io::Write) {
        match self {
            Shell::Bash => shells::Bash.generate(cmd, buf),
            Shell::Elvish => shells::Elvish.generate(cmd, buf),
            Shell::Fish => shells::Fish.generate(cmd, buf),
            Shell::PowerShell => shells::PowerShell.generate(cmd, buf),
            Shell::Zsh => shells::Zsh.generate(cmd, buf),
            Shell::Fig => clap_complete_fig::Fig.generate(cmd, buf),
        }
    }
}

fn render_shell_completion(shell: Shell) -> anyhow::Result<String> {
    use clap::CommandFactory;

    let mut cmd = Opt::command();
    let name = cmd.get_name().to_string();
    let mut rendered = vec![];
    generate_completion(shell.clone(), &mut cmd, name, &mut rendered);
    let mut rendered = String::from_utf8(rendered)
        .context("shell completion generator produced non-UTF-8 output")?;

    // ThinkTerm is the canonical command, but the legacy `wezterm`
    // launcher remains supported. Register that name without maintaining a
    // second, independently generated command tree.
    match shell {
        Shell::Bash => {
            rendered = rendered
                .lines()
                .map(|line| {
                    if line.trim_start().starts_with("complete -F _thinkterm")
                        && line.ends_with(" thinkterm")
                    {
                        format!("{line} wezterm")
                    } else {
                        line.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            rendered.push('\n');
        }
        Shell::Fish => {
            rendered.push_str("\ncomplete -c wezterm -w thinkterm\n");
        }
        Shell::Zsh => {
            rendered = rendered.replacen("#compdef thinkterm", "#compdef thinkterm wezterm", 1);
            rendered = rendered.replacen(
                "compdef _thinkterm thinkterm\n",
                "compdef _thinkterm thinkterm wezterm\n",
                1,
            );
        }
        Shell::Elvish => {
            rendered.push_str(
                "\nset edit:completion:arg-completer[wezterm] = $edit:completion:arg-completer[thinkterm]\n",
            );
        }
        Shell::PowerShell => {
            rendered = rendered.replacen(
                "-CommandName 'thinkterm' -ScriptBlock",
                "-CommandName 'thinkterm', 'wezterm' -ScriptBlock",
                1,
            );
        }
        Shell::Fig => {
            rendered = rendered.replacen(
                "  name: \"thinkterm\",",
                "  name: [\"thinkterm\", \"wezterm\"],",
                1,
            );
        }
    }

    Ok(rendered)
}

#[cfg(test)]
mod shell_completion_tests {
    use super::*;

    #[test]
    fn bash_registers_canonical_and_legacy_commands() {
        let completion = render_shell_completion(Shell::Bash).unwrap();
        assert!(completion.contains("complete -F _thinkterm"));
        assert!(completion.contains("thinkterm wezterm"));
    }

    #[test]
    fn zsh_registers_canonical_and_legacy_commands() {
        let completion = render_shell_completion(Shell::Zsh).unwrap();
        assert!(completion.starts_with("#compdef thinkterm wezterm\n"));
        assert!(completion.contains("compdef _thinkterm thinkterm wezterm\n"));
    }

    #[test]
    fn fish_wraps_the_canonical_command_for_legacy_users() {
        let completion = render_shell_completion(Shell::Fish).unwrap();
        assert!(completion.contains("complete -c thinkterm"));
        assert!(completion.ends_with("complete -c wezterm -w thinkterm\n"));
    }

    #[test]
    fn elvish_registers_canonical_and_legacy_commands() {
        let completion = render_shell_completion(Shell::Elvish).unwrap();
        assert!(completion.contains("edit:completion:arg-completer[thinkterm]"));
        assert!(completion.ends_with(
            "set edit:completion:arg-completer[wezterm] = $edit:completion:arg-completer[thinkterm]\n"
        ));
    }

    #[test]
    fn powershell_registers_canonical_and_legacy_commands() {
        let completion = render_shell_completion(Shell::PowerShell).unwrap();
        assert!(completion.contains(
            "Register-ArgumentCompleter -Native -CommandName 'thinkterm', 'wezterm' -ScriptBlock"
        ));
    }

    #[test]
    fn fig_registers_canonical_and_legacy_commands() {
        let completion = render_shell_completion(Shell::Fig).unwrap();
        assert!(completion.contains("name: [\"thinkterm\", \"wezterm\"]"));
    }
}

#[derive(Debug, Parser, Clone)]
enum SubCommand {
    #[command(
        name = "start",
        about = "Start the GUI, optionally running an alternative program [aliases: -e]"
    )]
    Start(StartCommand),

    /// Start the GUI in blocking mode. You shouldn't see this, but you
    /// may see it in shell completions because of this open clap issue:
    /// <https://github.com/clap-rs/clap/issues/1335>
    #[command(short_flag_alias = 'e', hide = true)]
    BlockingStart(StartCommand),

    #[command(name = "ssh", about = "Establish an ssh session")]
    Ssh(SshCommand),

    #[command(name = "serial", about = "Open a serial port")]
    Serial(SerialCommand),

    #[command(name = "connect", about = "Connect to ThinkTerm multiplexer")]
    Connect(ConnectCommand),

    #[command(name = "tui", about = "Open the ThinkTerm terminal interface")]
    Tui(TuiCommand),

    #[command(name = "ls-fonts", about = "Display information about fonts")]
    LsFonts(LsFontsCommand),

    #[command(name = "show-keys", about = "Show key assignments")]
    ShowKeys(ShowKeysCommand),

    /// Work with the configuration file without starting anything
    #[command(name = "config")]
    Config(config_check::ConfigCommand),

    #[command(
        name = "cli",
        about = "See and control panes, tabs and windows, and check on coding agents"
    )]
    Cli(cli::CliCommand),

    #[command(
        name = "run",
        about = "Run a Lua script that works with your panes: opens them, types in them, runs commands"
    )]
    Run(cli::ScriptCommand),

    #[command(name = "imgcat", about = "Output an image to the terminal")]
    ImageCat(ImgCatCommand),

    #[command(
        name = "set-working-directory",
        about = "Advise the terminal of the current working directory by \
                 emitting an OSC 7 escape sequence"
    )]
    SetCwd(SetCwdCommand),

    #[command(name = "record", about = "Record a terminal session as an asciicast")]
    Record(asciicast::RecordCommand),

    #[command(name = "replay", about = "Replay an asciicast terminal session")]
    Replay(asciicast::PlayCommand),

    #[command(name = "update", about = "Check for a newer release and install it")]
    Update(UpdateCommand),

    #[command(
        name = "plugin",
        about = "List, turn on and off, reload and run plugins"
    )]
    Plugin(plugin::PluginCommand),

    #[command(
        name = "skill",
        about = "Install ThinkTerm's skill and session-start hook into coding agents"
    )]
    Skill(skill::SkillCommand),

    #[cfg(feature = "tailnet")]
    #[command(
        name = "tailnet",
        about = "Join a tailnet without the Tailscale app, for this machine's mux server"
    )]
    Tailnet(tailnet::TailnetCommand),

    #[cfg(feature = "tailnet")]
    #[command(
        name = "wireguard",
        about = "Reach hosts through WireGuard tunnels of ThinkTerm's own, from a .conf"
    )]
    Wireguard(wireguard::WireguardCommand),

    /// Write a project's file listing for search. The desktop runs this on a
    /// remote host over ssh; it is not meant to be run by hand.
    #[command(name = "list-files", hide = true)]
    ListFiles(ListFilesCommand),

    /// What ThinkTerm on another device asks of this computer over ssh; it
    /// is not meant to be run by hand.
    #[command(name = "host", hide = true)]
    Host(host::HostCommand),

    /// Generate shell completion information
    #[command(name = "shell-completion")]
    ShellCompletion {
        /// Which shell to generate for
        #[arg(long, value_parser)]
        shell: Shell,
    },
}

#[derive(Debug, Parser, Clone, Default)]
struct TuiCommand {
    /// Mux client domains to show. Defaults to Local when omitted; remote
    /// domains can also be attached later from the Connections panel.
    #[arg(value_name = "DOMAIN")]
    domains: Vec<String>,

    /// Window class used to discover a running ThinkTerm GUI socket.
    #[arg(long, default_value = wezterm_gui_subcommands::DEFAULT_WINDOW_CLASS)]
    class: String,

    /// Prefer connecting to a background mux server.
    /// The default is to prefer connecting to a running ThinkTerm GUI instance.
    #[arg(long = "prefer-mux")]
    prefer_mux: bool,

    /// Override the independent ThinkTerm TUI settings file.
    #[arg(long, value_name = "PATH")]
    tui_config: Option<std::path::PathBuf>,
}

use termwiz::escape::osc::{
    ITermDimension, ITermFileData, ITermProprietary, OperatingSystemCommand,
};

#[derive(Debug, Parser, Clone)]
struct ImgCatCommand {
    /// Specify the display width; defaults to "auto" which automatically selects
    /// an appropriate size.  You may also use an integer value `N` to specify the
    /// number of cells, or `Npx` to specify the number of pixels, or `N%` to
    /// size relative to the terminal width.
    #[arg(long = "width")]
    width: Option<ITermDimension>,
    /// Specify the display height; defaults to "auto" which automatically selects
    /// an appropriate size.  You may also use an integer value `N` to specify the
    /// number of cells, or `Npx` to specify the number of pixels, or `N%` to
    /// size relative to the terminal height.
    #[arg(long = "height")]
    height: Option<ITermDimension>,
    /// Do not respect the aspect ratio.  The default is to respect the aspect
    /// ratio
    #[arg(long = "no-preserve-aspect-ratio")]
    no_preserve_aspect_ratio: bool,

    /// Set the cursor position prior to displaying the image.
    /// The default is to use the current cursor position.
    /// Coordinates are expressed in cells with 0,0 being the top left
    /// cell position.
    #[arg(long, value_parser=ValueParser::new(x_comma_y))]
    position: Option<ImagePosition>,

    /// Do not move the cursor after displaying the image.
    /// Note that when used like this from the shell, there is a very
    /// high chance that shell prompt will overwrite the image;
    /// you may wish to also use `--hold` in that case.
    #[arg(long)]
    no_move_cursor: bool,

    /// Wait for enter/escape/ctrl-c/ctrl-d to be pressed after displaying the image
    #[arg(long)]
    hold: bool,

    /// How to manage passing the escape through to tmux
    #[arg(long, value_parser)]
    tmux_passthru: Option<TmuxPassthru>,

    /// Set the maximum number of pixels per image frame.
    /// Images will be scaled down so that they do not exceed this size,
    /// unless `--no-resample` is also used.
    /// The default value matches the limit set by ThinkTerm.
    /// Note that resampling the image here will reduce any animated
    /// images to a single frame.
    #[arg(long, default_value = "25000000")]
    max_pixels: usize,

    /// Do not resample images whose frames are larger than the
    /// max-pixels value.
    /// Note that this will typically result in the image refusing
    /// to display in ThinkTerm.
    #[arg(long)]
    no_resample: bool,

    /// Specify the image format to use to encode resampled/resized
    /// images.  The default is to match the input format, but you
    /// can choose an alternative format.
    #[arg(long, default_value = "input")]
    resample_format: ResampleImageFormat,

    /// Specify the filtering technique used when resizing/resampling
    /// images.  The default is a reasonable middle ground of speed
    /// and quality.
    ///
    /// See <https://docs.rs/image/latest/image/imageops/enum.FilterType.html#examples>
    /// for examples of the different techniques and their tradeoffs.
    #[arg(long, default_value = "catmull-rom")]
    resample_filter: ResampleFilter,

    /// Pre-process the image to resize it to the specified dimensions,
    /// expressed as eg: 800x600 (width x height).
    /// The resize is independent of other parameters that control
    /// the image placement and dimensions in the terminal; this is provided
    /// as a convenience preprocessing step.
    ///
    /// Resizing animated images will reduce the image to a single frame.
    ///
    /// The `--resample-filter` and `--resample-format` options give
    /// some control over the quality of the resizing operation and
    /// the image format used.
    #[arg(long, name="WIDTHxHEIGHT", value_parser=ValueParser::new(width_x_height))]
    resize: Option<ImageDimension>,

    /// When resampling or resizing, display some diagnostics
    /// around the timing/performance of that operation.
    #[arg(long)]
    show_resample_timing: bool,

    /// The name of the image file to be displayed.
    /// If omitted, will attempt to read it from stdin.
    #[arg(value_parser, value_hint=ValueHint::FilePath)]
    file_name: Option<OsString>,
}

#[derive(Clone, Copy, Debug)]
struct ImagePosition {
    x: u32,
    y: u32,
}

fn x_comma_y(arg: &str) -> Result<ImagePosition, String> {
    if let Some(eq) = arg.find(',') {
        let (left, right) = arg.split_at(eq);
        let x = left.parse().map_err(|err| {
            format!("Expected x,y to be integer values, got {arg}. '{left}': {err:#}")
        })?;
        let y = right[1..].parse().map_err(|err| {
            format!("Expected x,y to be integer values, got {arg}. '{right}': {err:#}")
        })?;
        Ok(ImagePosition { x, y })
    } else {
        Err(format!("Expected x,y, but got {}", arg))
    }
}

#[derive(Clone, Copy, Debug)]
struct ImageDimension {
    width: u32,
    height: u32,
}

fn width_x_height(arg: &str) -> Result<ImageDimension, String> {
    if let Some(eq) = arg.find('x') {
        let (left, right) = arg.split_at(eq);
        let width = left.parse().map_err(|err| {
            format!("Expected WxH to be integer values, got {arg}. '{left}': {err:#}")
        })?;
        let height = right[1..].parse().map_err(|err| {
            format!("Expected WxH to be integer values, got {arg}. '{right}': {err:#}")
        })?;
        Ok(ImageDimension { width, height })
    } else {
        Err(format!("Expected WxH, but got {}", arg))
    }
}

#[derive(Copy, Clone, Debug, ValueEnum, Default)]
enum ResampleFilter {
    Nearest,
    Triangle,
    #[default]
    CatmullRom,
    Gaussian,
    Lanczos3,
}

#[derive(Copy, Clone, Debug, ValueEnum, Default)]
enum ResampleImageFormat {
    Png,
    Jpeg,
    #[default]
    Input,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ImageInfo {
    pub width: u32,
    pub height: u32,
    pub format: image::ImageFormat,
}

impl ImgCatCommand {
    fn compute_image_cell_dimensions(
        &self,
        info: ImageInfo,
        term_size: ScreenSize,
    ) -> (usize, usize) {
        let physical_cols = term_size.cols;
        let physical_rows = term_size.rows;
        let cell_pixel_width = term_size.xpixel;
        let cell_pixel_height = term_size.ypixel;
        let pixel_width = cell_pixel_width * physical_cols;
        let pixel_height = cell_pixel_height * physical_rows;

        let width = self
            .width
            .unwrap_or_default()
            .to_pixels(cell_pixel_width, physical_cols);
        let height = self
            .height
            .unwrap_or_default()
            .to_pixels(cell_pixel_height, physical_rows);

        // Compute any Automatic dimensions
        let aspect = info.width as f32 / info.height as f32;

        let (width, height) = match (width, height) {
            (None, None) => {
                // Take the image's native size
                let width = info.width as usize;
                let height = info.height as usize;
                // but ensure that it fits
                if width as usize > pixel_width || height as usize > pixel_height {
                    let width = width as f32;
                    let height = height as f32;
                    let mut candidates = vec![];

                    let x_scale = pixel_width as f32 / width;
                    if height * x_scale <= pixel_height as f32 {
                        candidates.push((pixel_width, (height * x_scale) as usize));
                    }
                    let y_scale = pixel_height as f32 / height;
                    if width * y_scale <= pixel_width as f32 {
                        candidates.push(((width * y_scale) as usize, pixel_height));
                    }

                    candidates.sort_by(|a, b| (a.0 * a.1).cmp(&(b.0 * b.1)));

                    candidates.pop().unwrap()
                } else {
                    (width, height)
                }
            }
            (Some(w), None) => {
                let h = w as f32 / aspect;
                (w, h as usize)
            }
            (None, Some(h)) => {
                let w = h as f32 * aspect;
                (w as usize, h)
            }
            (Some(w), Some(_)) if !self.no_preserve_aspect_ratio => {
                let h = w as f32 / aspect;
                (w, h as usize)
            }
            (Some(w), Some(h)) => (w, h),
        };

        // And convert to cells
        (width / cell_pixel_width, height / cell_pixel_height)
    }

    fn image_dimensions(data: &[u8]) -> anyhow::Result<ImageInfo> {
        let reader = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format()?;
        let format = reader
            .format()
            .ok_or_else(|| anyhow::anyhow!("unknown image format!?"))?;
        let (width, height) = reader.into_dimensions()?;
        Ok(ImageInfo {
            width,
            height,
            format,
        })
    }

    fn resize_image(
        &self,
        data: &[u8],
        target_width: u32,
        target_height: u32,
        image_info: ImageInfo,
    ) -> anyhow::Result<(Vec<u8>, ImageInfo)> {
        let start = std::time::Instant::now();
        let im = image::load_from_memory(data).with_context(|| match self.file_name.as_ref() {
            Some(file_name) => format!("loading image from file {file_name:?}"),
            None => format!("loading image from stdin"),
        })?;
        if self.show_resample_timing {
            eprintln!(
                "loading image took {:?} for {} stored bytes -> {image_info:?}",
                start.elapsed(),
                data.len()
            );
        }

        let start = std::time::Instant::now();
        use image::imageops::FilterType;
        let filter = match self.resample_filter {
            ResampleFilter::Nearest => FilterType::Nearest,
            ResampleFilter::Triangle => FilterType::Triangle,
            ResampleFilter::CatmullRom => FilterType::CatmullRom,
            ResampleFilter::Gaussian => FilterType::Gaussian,
            ResampleFilter::Lanczos3 => FilterType::Lanczos3,
        };
        let im = im.resize_to_fill(target_width, target_height, filter);
        if self.show_resample_timing {
            eprintln!("resizing took {:?}", start.elapsed());
        }

        let mut data = vec![];
        let start = std::time::Instant::now();

        let output_format = match self.resample_format {
            ResampleImageFormat::Png => image::ImageFormat::Png,
            ResampleImageFormat::Jpeg => image::ImageFormat::Jpeg,
            ResampleImageFormat::Input => image_info.format,
        };
        im.write_to(&mut std::io::Cursor::new(&mut data), output_format)
            .with_context(|| format!("encoding resampled image as {output_format:?}"))?;

        let new_info = ImageInfo {
            width: target_width,
            height: target_height,
            format: output_format,
        };

        if self.show_resample_timing {
            eprintln!(
                "encoding took {:?} to produce {} stored bytes -> {new_info:?}",
                start.elapsed(),
                data.len()
            );
        }

        Ok((data, new_info))
    }

    fn get_image_data(&self) -> anyhow::Result<(Vec<u8>, ImageInfo)> {
        let mut data = Vec::new();
        if let Some(file_name) = self.file_name.as_ref() {
            let mut f = std::fs::File::open(file_name)
                .with_context(|| anyhow!("reading image file: {:?}", file_name))?;
            f.read_to_end(&mut data)?;
        } else {
            let mut stdin = std::io::stdin();
            stdin.read_to_end(&mut data)?;
        }

        let image_info = Self::image_dimensions(&data)?;

        let (data, image_info) = if let Some(dimension) = self.resize {
            self.resize_image(&data, dimension.width, dimension.height, image_info)?
        } else {
            (data, image_info)
        };

        let total_pixels = image_info.width.saturating_mul(image_info.height) as usize;

        if !self.no_resample && total_pixels > self.max_pixels {
            let max_area = self.max_pixels as f32;
            let area = total_pixels as f32;

            let scale = area / max_area;

            let target_width = (image_info.width as f32 / scale).floor() as u32;
            let target_height = (image_info.height as f32 / scale).floor() as u32;

            self.resize_image(&data, target_width, target_height, image_info)
        } else {
            Ok((data, image_info))
        }
    }

    fn run(&self) -> anyhow::Result<()> {
        let (data, image_info) = self.get_image_data()?;

        let caps = Capabilities::new_from_env()?;
        let mut term = termwiz::terminal::new_terminal(caps)?;
        term.set_raw_mode()?;

        let mut probe = term
            .probe_capabilities()
            .ok_or_else(|| anyhow!("Terminal has no prober?"))?;

        let xt_version = probe.xt_version()?;

        let term_size = probe.screen_size()?;

        let is_tmux = xt_version.is_tmux();

        // TODO: ideally we'd do some kind of probing to see if conpty
        // is in the mix. For now we just assume that if we are on windows
        // then it must be in there somewhere.
        let is_conpty = cfg!(windows);

        // Not all systems understand that the cursor should move as
        // part of processing the image escapes, so we need to move it
        // explicitly after we've drawn things.
        // We can only do this reasonably sanely if we aren't setting
        // the absolute position.
        let needs_force_cursor_move = !self.no_move_cursor && !self.position.is_some() && (is_tmux || is_conpty)
            // We can only use forced movement if we know the pixel geometry
            && (term_size.xpixel != 0 && term_size.ypixel != 0);

        term.set_cooked_mode()?;

        let save_cursor = Esc::Code(EscCode::DecSaveCursorPosition);
        let restore_cursor = Esc::Code(EscCode::DecRestoreCursorPosition);

        if let Some(position) = &self.position {
            let csi = termwiz::escape::CSI::Cursor(
                termwiz::escape::csi::Cursor::CharacterAndLinePosition {
                    col: OneBased::from_zero_based(position.x),
                    line: OneBased::from_zero_based(position.y),
                },
            );
            print!("{save_cursor}{csi}");
        }

        let image_dims = self.compute_image_cell_dimensions(image_info, term_size);

        if let ((_cursor_x, cursor_y), true) = (image_dims, needs_force_cursor_move) {
            // Before we emit the image, we need to emit some new lines so that
            // if the image would scroll the display, things end up in the right place
            let new_lines = "\n".repeat(cursor_y);
            print!("{new_lines}");

            // and move back up again.
            // Note that we lose the x cursor position and land back in the first
            // column as a result of doing this.
            term.render(&[Change::CursorPosition {
                x: Position::Absolute(0),
                y: Position::Relative(-1 * (cursor_y as isize)),
            }])?;
        }

        let osc = OperatingSystemCommand::ITermProprietary(ITermProprietary::File(Box::new(
            ITermFileData {
                name: None,
                size: Some(data.len()),
                width: self.width.unwrap_or_default(),
                height: self.height.unwrap_or_default(),
                preserve_aspect_ratio: !self.no_preserve_aspect_ratio,
                inline: true,
                do_not_move_cursor: self.no_move_cursor,
                data,
            },
        )));
        let encoded = self
            .tmux_passthru
            .unwrap_or_default()
            .encode(osc.to_string());
        println!("{encoded}");

        if let ((_cursor_x, cursor_y), true) = (image_dims, needs_force_cursor_move) {
            // tell the terminal that doesn't fully understand the image sequence
            // to move the cursor to where it should end up
            term.render(&[Change::CursorPosition {
                x: Position::Absolute(0),
                y: Position::Relative(cursor_y as isize),
            }])?;
        } else if self.position.is_some() {
            print!("{restore_cursor}");
        }

        if self.hold {
            term.set_raw_mode()?;
            while let Ok(Some(event)) = term.poll_input(None) {
                match event {
                    InputEvent::Key(
                        KeyEvent {
                            key: KeyCode::Enter | KeyCode::Escape,
                            modifiers: _,
                        }
                        | KeyEvent {
                            key: KeyCode::Char('c') | KeyCode::Char('d'),
                            modifiers: Modifiers::CTRL,
                        },
                    ) => {
                        break;
                    }
                    _ => {}
                }
            }
        }

        Ok(())
    }
}

/// `thinkterm update`: the one-command upgrade for a copy that install.sh
/// put here. Anything else (a deb, Homebrew, an AppImage, a build from
/// source) has its own updater, and the command names it instead of
/// touching files it does not own.
#[derive(Debug, Parser, Clone)]
struct UpdateCommand {
    /// Only report whether a newer release exists; install nothing.
    #[arg(long)]
    check: bool,

    /// Install without asking for confirmation.
    #[arg(long, short = 'y')]
    yes: bool,

    /// Install this release instead of the latest one (a downgrade is
    /// allowed).
    #[arg(long, value_name = "VERSION")]
    version: Option<String>,
}

impl UpdateCommand {
    fn run(&self) -> anyhow::Result<()> {
        use thinkterm_update::{InstallMethod, INSTALL_SCRIPT_URL};

        let current = thinkterm_update::running_release_version();
        let method = InstallMethod::detect();

        let mut target = match &self.version {
            Some(tag) => thinkterm_update::get_release_by_tag(tag.trim_start_matches('v'))
                .or_else(|_| thinkterm_update::get_release_by_tag(tag))
                .with_context(|| format!("release {tag} not found"))?,
            None => thinkterm_update::get_latest_release_info()
                .context("looking up the latest release on GitHub")?,
        };
        let target_version = target.tag_name.trim_start_matches('v').to_string();

        println!("running:  {current}");
        if self.version.is_some() {
            println!("target:   {target_version}");
        } else {
            println!("latest:   {target_version}");
        }
        println!("install:  {}", method.how_to_update());

        // A package made by hand with the release's own version is behind it
        // once the release's code is the later one.
        let verdict = thinkterm_update::judge_release(&mut target, &current, None);
        let newer = verdict.newer;
        if self.version.is_none() && !newer {
            if thinkterm_update::is_release_version(&current) {
                println!("You are on the latest release.");
            } else {
                println!(
                    "This is not a release build, so there is nothing to compare it against; \
                     {} is the latest release.",
                    target_version
                );
            }
            return Ok(());
        }
        if self.check {
            if verdict.new_build {
                println!("A newer build of {target_version} is available: {}", target.html_url);
            } else if newer {
                println!("A newer release is available: {}", target.html_url);
            } else {
                println!("Release page: {}", target.html_url);
            }
            return Ok(());
        }

        if matches!(method, InstallMethod::WindowsInstaller) || (cfg!(windows) && matches!(method, InstallMethod::Unknown)) {
            if !self.yes {
                print!(
                    "Download the {target_version} installer and run it? ThinkTerm keeps running \
                     and moves to {target_version} when it restarts. [y/N] "
                );
                std::io::stdout().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim(), "y" | "Y" | "yes") {
                    println!("Not installing.");
                    return Ok(());
                }
            }
            {
                let mut progress = CliInstallProgress::new();
                thinkterm_update::run_windows_installer(&target, &mut |p| progress.report(p))?;
            }
            println!(
                "Installed {target_version}. A running thinkterm-mux-server or GUI keeps the old \
                 build until it is restarted."
            );
            return Ok(());
        }

        let Some(manifest) = method.manifest_for_install() else {
            println!();
            println!("Not installing: {}.", method.how_to_update());
            println!("Release page: {}", target.html_url);
            if cfg!(unix) {
                println!(
                    "To switch this machine to script-managed installs instead, run:\n  \
                     curl -fsSL {INSTALL_SCRIPT_URL} | sh"
                );
            }
            return Ok(());
        };

        if !self.yes {
            match &method {
                InstallMethod::MacAppBundle(app) => print!(
                    "Replace {} with {} and link its command-line tools under {}/bin? [y/N] ",
                    app.display(),
                    target_version,
                    manifest.prefix
                ),
                _ => print!(
                    "Install {} ({} variant, under {})? [y/N] ",
                    target_version, manifest.variant, manifest.prefix
                ),
            }
            std::io::stdout().flush()?;
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            if !matches!(answer.trim(), "y" | "Y" | "yes") {
                println!("Not installing.");
                return Ok(());
            }
        }

        let installed = {
            let mut progress = CliInstallProgress::new();
            thinkterm_update::run_local_installer(&manifest, &target, &mut |p| progress.report(p))
        };
        if let Err(err) = installed {
            println!();
            println!("The installer failed ({err:#}); nothing was changed.");
            println!("If it refused this machine (glibc, musl, architecture), a release binary cannot run here.");
            println!("{}", thinkterm_update::build_from_source_instructions(&target_version));
            anyhow::bail!("update failed");
        }
        println!();
        // The installer has said what still runs the old build, and on a
        // server moved the mux server over itself.
        println!("Installed {target_version}. What still runs the old build is listed above.");
        Ok(())
    }
}

/// Download progress for `thinkterm update`: one line rewritten in place when
/// a person is watching the terminal, the size once otherwise. The line is
/// ended once the download is in, and when this is dropped with the line
/// still open, so nothing printed afterwards -- a note, an error -- lands on
/// the end of it.
struct CliInstallProgress {
    watched: bool,
    announced: bool,
    line_open: bool,
    completed: bool,
}

impl CliInstallProgress {
    fn new() -> Self {
        use std::io::IsTerminal;
        Self {
            watched: std::io::stderr().is_terminal(),
            announced: false,
            line_open: false,
            completed: false,
        }
    }

    fn report(&mut self, progress: thinkterm_update::InstallProgress) {
        use thinkterm_update::{format_size, InstallProgress};
        match progress {
            InstallProgress::Downloading { done, total } => {
                if self.watched {
                    // The last report repeats the one that finished the line.
                    if done >= total && self.completed {
                        return;
                    }
                    // Cleared first: a retry restarts the count, and a
                    // shorter line would leave the old one's tail behind.
                    eprint!(
                        "\r\x1b[Kdownloading: {} of {}",
                        format_size(done),
                        format_size(total)
                    );
                    self.line_open = true;
                    self.completed = done >= total;
                    if self.completed {
                        self.end_line();
                    }
                } else if !self.announced {
                    eprintln!("downloading {}...", format_size(total));
                }
                self.announced = true;
            }
            InstallProgress::Installing => {
                self.end_line();
                eprintln!("installing...");
            }
        }
    }

    fn end_line(&mut self) {
        if std::mem::take(&mut self.line_open) {
            eprintln!();
        }
    }
}

impl Drop for CliInstallProgress {
    fn drop(&mut self) {
        self.end_line();
    }
}

#[derive(Debug, Parser, Clone)]
struct ListFilesCommand {
    /// The project folder.
    #[arg(value_parser, value_hint = ValueHint::DirPath, required_unless_present = "root_word")]
    root: Option<std::path::PathBuf>,

    /// The project folder as `thinkterm_proto::host::word` writes it, for a
    /// host whose shell quotes in a way of its own.
    #[arg(long, value_name = "WORD", value_parser = host::unword, conflicts_with = "root")]
    root_word: Option<String>,

    /// Leave out what the project's .gitignore excludes.
    #[arg(long)]
    respect_gitignore: bool,

    /// Stop after this many entries (at most the index limit).
    #[arg(long, default_value_t = thinkterm_file_index::ENTRY_LIMIT)]
    limit: usize,

    /// Stop after this many seconds.
    #[arg(long, default_value_t = 20)]
    time_limit: u64,
}

impl ListFilesCommand {
    fn run(&self) -> anyhow::Result<()> {
        let limit = self.limit.min(thinkterm_file_index::ENTRY_LIMIT);
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(self.time_limit.min(120));
        let folder = |path: &str| thinkterm_proto::host::folder_here(path, &config::HOME_DIR);
        let root = match (&self.root, &self.root_word) {
            (Some(root), _) => root.to_str().map_or_else(|| root.clone(), folder),
            (None, word) => folder(word.as_deref().unwrap_or_default()),
        };
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        thinkterm_file_index::write_listing(
            &root,
            self.respect_gitignore,
            limit,
            deadline,
            &mut out,
        )
        .map_err(stdout_error)
        .with_context(|| format!("listing {}", root.display()))
    }
}

#[derive(Debug, Parser, Clone)]
struct SetCwdCommand {
    /// The directory to specify.
    /// If omitted, will use the current directory of the process itself.
    #[arg(value_parser, value_hint=ValueHint::DirPath)]
    cwd: Option<OsString>,

    /// How to manage passing the escape through to tmux
    #[arg(long, value_parser)]
    tmux_passthru: Option<TmuxPassthru>,

    /// The hostname to use in the constructed file:// URL.
    /// If omitted, the system hostname will be used.
    #[arg(value_parser, value_hint=ValueHint::Hostname)]
    host: Option<OsString>,
}

impl SetCwdCommand {
    fn run(&self) -> anyhow::Result<()> {
        let mut cwd = std::env::current_dir()?;
        if let Some(dir) = &self.cwd {
            cwd.push(dir);
        }

        let mut url = url::Url::from_directory_path(&cwd)
            .map_err(|_| anyhow::anyhow!("cwd {} is not an absolute path", cwd.display()))?;
        let host = match self.host.as_ref() {
            Some(h) => h.clone(),
            None => hostname::get()?,
        };
        let host = host.to_str().unwrap_or("localhost");
        url.set_host(Some(host))?;

        let osc = OperatingSystemCommand::CurrentWorkingDirectory(url.into());
        let tmux = self.tmux_passthru.unwrap_or_default();
        let encoded = tmux.encode(osc.to_string());
        print!("{encoded}");
        if tmux.enabled() {
            // Tmux understands OSC 7 but won't automatically pass it through.
            // <https://github.com/tmux/tmux/issues/3127#issuecomment-1076300455>
            // Let's do it again explicitly now.
            print!("{osc}");
        }
        Ok(())
    }
}

#[derive(Copy, Clone, Debug, ValueEnum, Default)]
enum TmuxPassthru {
    Disable,
    Enable,
    #[default]
    Detect,
}

impl TmuxPassthru {
    fn is_tmux() -> bool {
        std::env::var_os("TMUX").is_some()
    }

    fn enabled(&self) -> bool {
        match self {
            Self::Enable => true,
            Self::Detect => Self::is_tmux(),
            Self::Disable => false,
        }
    }

    fn encode(&self, content: String) -> String {
        if self.enabled() {
            let mut result = "\u{1b}Ptmux;".to_string();
            for c in content.chars() {
                if c == '\u{1b}' {
                    // Quote the escape by doubling it up
                    result.push(c);
                }
                result.push(c);
            }
            result.push_str("\u{1b}\\");
            result
        } else {
            content
        }
    }
}

fn terminate_with_error_message(err: &str, status: i32) -> ! {
    log::error!("{}; terminating", err);
    std::process::exit(status);
}

/// A write to stdout found its reader gone: `| head` has the lines it
/// wanted. Only the command's own output is marked this way, so a broken
/// pipe anywhere else -- the installer an update feeds, say -- still fails.
#[derive(Debug)]
struct StdoutClosed;

impl std::fmt::Display for StdoutClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stdout was closed")
    }
}

impl std::error::Error for StdoutClosed {}

/// For the `?` on a write to stdout.
fn stdout_error(err: impl Into<std::io::Error>) -> anyhow::Error {
    let err = err.into();
    if err.kind() == std::io::ErrorKind::BrokenPipe {
        StdoutClosed.into()
    } else {
        err.into()
    }
}

fn reader_closed(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| cause.is::<StdoutClosed>())
}

fn terminate_with_error(err: anyhow::Error) -> ! {
    // The reader being done is not this command failing.
    if reader_closed(&err) {
        std::process::exit(0);
    }
    terminate_with_error_message(&format!("{:#}", err), cli::exit_status(&err));
}

#[cfg(test)]
mod stdout_closed_tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn only_a_closed_stdout_ends_quietly() {
        let closed = stdout_error(Error::from(ErrorKind::BrokenPipe));
        assert!(reader_closed(&closed));
        assert!(reader_closed(&closed.context("listing /home/user")));
        // The same error from anywhere else -- an installer that quit before
        // reading its script -- is still a failure.
        assert!(!reader_closed(&Error::from(ErrorKind::BrokenPipe).into()));
        let denied = Error::from(ErrorKind::PermissionDenied);
        assert!(!reader_closed(&stdout_error(denied)));
        // serde_json hands the io error back.
        let json = serde_json::to_writer(ClosedPipe, &[1, 2, 3]).unwrap_err();
        assert!(reader_closed(&stdout_error(json)));
    }
}

fn main() {
    config::designate_this_as_the_main_thread();
    config::assign_error_callback(mux::connui::show_configuration_error_message);
    if let Err(e) = run() {
        terminate_with_error(e);
    }
    Mux::shutdown();
}

fn init_config(opts: &Opt) -> anyhow::Result<ConfigHandle> {
    config::common_init(
        opts.config_file.as_ref(),
        &opts.config_override,
        opts.skip_config,
    )
    .context("config::common_init")?;
    config::ignore_native_settings_changes();
    let config = config::configuration();
    config.update_ulimit()?;
    if let Some(value) = &config.default_ssh_auth_sock {
        std::env::set_var("SSH_AUTH_SOCK", value);
    }
    Ok(config)
}

fn run() -> anyhow::Result<()> {
    env_bootstrap::bootstrap();
    // Updates from here through the system's curl, which goes through the
    // proxy the environment names; see `thinkterm_update::curl_transport`.
    thinkterm_update::set_transport(thinkterm_update::curl_transport);

    let saver = UmaskSaver::new();

    let opts = Opt::parse();

    match opts
        .cmd
        .as_ref()
        .cloned()
        .unwrap_or_else(|| SubCommand::Start(StartCommand::default()))
    {
        SubCommand::Start(_)
        | SubCommand::BlockingStart(_)
        | SubCommand::LsFonts(_)
        | SubCommand::ShowKeys(_)
        | SubCommand::Ssh(_)
        | SubCommand::Serial(_)
        | SubCommand::Connect(_) => delegate_to_gui(saver),
        SubCommand::ImageCat(cmd) => cmd.run(),
        SubCommand::SetCwd(cmd) => cmd.run(),
        SubCommand::Config(cmd) => cmd.run(&opts),
        SubCommand::Cli(cli) => cli::run_cli(&opts, cli),
        SubCommand::Run(script) => {
            // What the script makes gets the access its user gives a file.
            drop(saver);
            cli::run_cli(&opts, cli::CliCommand::for_script(script))
        }
        SubCommand::Record(cmd) => cmd.run(init_config(&opts)?),
        SubCommand::Replay(cmd) => cmd.run(),
        SubCommand::Update(cmd) => cmd.run(),
        SubCommand::Plugin(cmd) => cmd.run(),
        SubCommand::Skill(cmd) => cmd.run(),
        #[cfg(feature = "tailnet")]
        SubCommand::Tailnet(cmd) => cmd.run(),
        #[cfg(feature = "tailnet")]
        SubCommand::Wireguard(cmd) => cmd.run(),
        SubCommand::ListFiles(cmd) => cmd.run(),
        SubCommand::Host(cmd) => cmd.run(),
        SubCommand::Tui(cmd) => {
            // Its SSH domains connect from this process.
            #[cfg(feature = "tailnet")]
            {
                thinkterm_tailnet::use_for_ssh();
                thinkterm_wireguard::use_for_ssh();
            }
            thinkterm_tui::run(
                init_config(&opts)?,
                thinkterm_tui::TuiOptions {
                    domains: cmd.domains,
                    class_name: cmd.class,
                    prefer_mux: cmd.prefer_mux,
                    tui_config_path: cmd.tui_config,
                },
            )
        }
        SubCommand::ShellCompletion { shell } => {
            let rendered = render_shell_completion(shell)?;
            std::io::stdout()
                .write_all(rendered.as_bytes())
                .map_err(stdout_error)?;
            Ok(())
        }
    }
}

fn delegate_to_gui(saver: UmaskSaver) -> anyhow::Result<()> {
    use std::process::Command;

    // Restore the original umask
    drop(saver);

    let exe_name = if cfg!(windows) {
        "thinkterm-gui.exe"
    } else {
        "thinkterm-gui"
    };

    let exe = std::env::current_exe()?;
    // On macOS this can be the link install.sh leaves in ~/.local/bin, and
    // the GUI is beside what that points at. Not on Windows, where the
    // canonical form is a verbatim path and there are no such links.
    #[cfg(unix)]
    let exe = exe.canonicalize().unwrap_or(exe);
    let exe = exe
        .parent()
        .ok_or_else(|| anyhow!("exe has no parent dir!?"))?
        .join(exe_name);

    if !exe.exists() {
        anyhow::bail!(
            "this ThinkTerm has no GUI to start: {} is not installed. `thinkterm tui` runs in \
             this terminal; the desktop install of ThinkTerm adds the GUI",
            exe.display()
        );
    }

    let mut cmd = Command::new(exe);
    if cfg!(windows) {
        cmd.arg("--attach-parent-console");
    }

    cmd.args(std::env::args_os().skip(1));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Clean up random fds, except when we're running in an AppImage.
        // AppImage relies on child processes keeping alive an fd that
        // references the mount point and if we close it as part of execing
        // the gui binary, the appimage gets unmounted before we can exec.
        if std::env::var_os("APPIMAGE").is_none() {
            portable_pty::unix::close_random_fds();
        }
        let res = cmd.exec();
        return Err(anyhow::anyhow!("failed to exec {cmd:?}: {res:?}"));
    }

    #[cfg(windows)]
    {
        let mut child = cmd.spawn()?;
        let status = child.wait()?;
        let code = status.code().unwrap_or(1);
        std::process::exit(code);
    }
}
