use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use steel_codegen::{CodegenOptions, NativeCpu, OptimizationLevel, Target};
use steel_mir::{MirProgram, PrettyPrinter};
use steel_span::{Diagnostic, FileId, Interner, SourceMap, Span};
use steel_types::PointerWidth;

const USAGE: &str = "\
Steel Stage 0 compiler

Usage
  stl check <file.stl> [--message-format human|json] [--agent]
  stl emit-mir <file.stl> [--opt]
  stl build <file.stl> -o <output> [--target native|wasm32-wasip1] [--cpu generic|native|avx2] [-O0|-O1|-O2|-O3] [--emit obj|exe|wasm] [--message-format human|json] [--agent]

Native x86-64 -O3 supports --profile-generate (object with __steel_profile_v1 callback)
or --profile-use <histogram> for guarded length specialization.
--agent selects closed Wasm with i32 inputs and result, no imports and a fixed execution budget.
Native builds default to an executable and require a system linker.
At -O3, --cpu=native permits AVX2 on supported hosts. --cpu=avx2 requires it.
The default --cpu=generic keeps objects portable across the baseline architecture.
Use --emit=obj to write a relocatable object. WASI builds write a .wasm module.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Emit {
    Object,
    Executable,
    Wasm,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MessageFormat {
    Human,
    Json,
}

#[derive(Debug)]
enum Profile {
    Generate,
    Use(PathBuf),
}

#[derive(Debug)]
enum Action {
    Check {
        source: PathBuf,
        message_format: MessageFormat,
        agent: bool,
    },
    EmitMir {
        source: PathBuf,
        optimize: bool,
    },
    Build {
        source: PathBuf,
        output: PathBuf,
        target: Target,
        optimization: OptimizationLevel,
        cpu: NativeCpu,
        profile: Option<Profile>,
        emit: Emit,
        message_format: MessageFormat,
        agent: bool,
    },
    Help,
}

fn main() -> ExitCode {
    let arguments = std::env::args_os()
        .skip(1)
        .map(|argument| argument.into_string())
        .collect::<Result<Vec<_>, _>>();
    let arguments = match arguments {
        Ok(arguments) => arguments,
        Err(_) => {
            eprintln!("error: command-line arguments must be valid UTF-8");
            return ExitCode::from(2);
        }
    };
    match parse_arguments(arguments.into_iter()) {
        Ok(action) => ExitCode::from(run(action)),
        Err(message) => {
            eprintln!("error: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn parse_arguments(arguments: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut arguments = arguments.peekable();
    let Some(command) = arguments.next() else {
        return Ok(Action::Help);
    };
    if matches!(command.as_str(), "-h" | "--help" | "help") {
        return Ok(Action::Help);
    }
    let mut message_format = MessageFormat::Human;
    let mut format_seen = false;
    let mut agent = false;
    let mut filtered = Vec::new();
    while let Some(argument) = arguments.next() {
        if matches!(command.as_str(), "check" | "build") && argument == "--agent" {
            if agent {
                return Err("duplicate --agent".to_owned());
            }
            agent = true;
        } else if matches!(command.as_str(), "check" | "build")
            && (argument == "--message-format" || argument.starts_with("--message-format="))
        {
            if format_seen {
                return Err("duplicate --message-format".to_owned());
            }
            format_seen = true;
            let value = if argument == "--message-format" {
                arguments
                    .next()
                    .ok_or_else(|| "missing message format".to_owned())?
            } else {
                argument["--message-format=".len()..].to_owned()
            };
            message_format = match value.as_str() {
                "human" => MessageFormat::Human,
                "json" => MessageFormat::Json,
                _ => return Err(format!("unknown message format {value}")),
            };
        } else {
            filtered.push(argument);
        }
    }
    let mut args = filtered.into_iter();
    let mut source = None;
    let mut filtered = Vec::new();
    while let Some(arg) = args.next() {
        if command == "build"
            && matches!(
                arg.as_str(),
                "-o" | "--target" | "--emit" | "--cpu" | "--profile-use"
            )
        {
            let value = args
                .next()
                .ok_or_else(|| format!("missing value after {arg}"))?;
            filtered.extend([arg, value]);
        } else if arg.starts_with('-') {
            filtered.push(arg);
        } else if source.replace(PathBuf::from(arg)).is_some() {
            return Err("expected one source file".to_owned());
        }
    }
    let source = source.ok_or_else(|| "missing source file".to_owned())?;
    let mut arguments = filtered.into_iter();
    match command.as_str() {
        "check" => {
            if arguments.next().is_some() {
                return Err("check accepts one source file".to_owned());
            }
            Ok(Action::Check {
                source,
                message_format,
                agent,
            })
        }
        "emit-mir" => {
            let mut optimize = false;
            for argument in arguments {
                if argument == "--opt" && !optimize {
                    optimize = true;
                } else {
                    return Err(format!("unknown emit-mir option {argument}"));
                }
            }
            Ok(Action::EmitMir { source, optimize })
        }
        "build" => {
            let mut output = None;
            let mut target = if agent {
                Target::Wasm32WasiP1
            } else {
                Target::Native
            };
            let mut cpu = None;
            let mut profile = None;
            let mut optimization = OptimizationLevel::O0;
            let mut emit = None;
            while let Some(argument) = arguments.next() {
                match argument.as_str() {
                    "-o" => {
                        let path = arguments
                            .next()
                            .ok_or_else(|| "missing value after -o".to_owned())?;
                        output = Some(PathBuf::from(path));
                    }
                    "--target" => {
                        let value = arguments
                            .next()
                            .ok_or_else(|| "missing target value".to_owned())?;
                        target = parse_target(&value)?;
                    }
                    "--profile-generate" if profile.is_none() => profile = Some(Profile::Generate),
                    _ if profile.is_none()
                        && (argument == "--profile-use"
                            || argument.starts_with("--profile-use=")) =>
                    {
                        let value = if let Some(path) = argument.strip_prefix("--profile-use=") {
                            path.to_owned()
                        } else {
                            arguments.next().ok_or("missing profile path")?
                        };
                        if value.is_empty() {
                            return Err("missing profile path".into());
                        }
                        profile = Some(Profile::Use(value.into()));
                    }
                    "--cpu" => {
                        let value = arguments
                            .next()
                            .ok_or_else(|| "missing CPU value".to_owned())?;
                        cpu = Some(parse_cpu(&value)?);
                    }
                    _ if argument.starts_with("--cpu=") => {
                        cpu = Some(parse_cpu(&argument["--cpu=".len()..])?);
                    }
                    "--emit" => {
                        let value = arguments
                            .next()
                            .ok_or_else(|| "missing emit value".to_owned())?;
                        emit = Some(parse_emit(&value)?);
                    }
                    "-O0" => optimization = OptimizationLevel::O0,
                    "-O1" => optimization = OptimizationLevel::O1,
                    "-O2" => optimization = OptimizationLevel::O2,
                    "-O3" => optimization = OptimizationLevel::O3,
                    _ if argument.starts_with("--target=") => {
                        target = parse_target(&argument["--target=".len()..])?;
                    }
                    _ if argument.starts_with("--emit=") => {
                        emit = Some(parse_emit(&argument["--emit=".len()..])?);
                    }
                    _ => return Err(format!("unknown build option {argument}")),
                }
            }
            let output = output.ok_or_else(|| "build requires -o <output>".to_owned())?;
            if agent && target != Target::Wasm32WasiP1 {
                return Err("--agent requires the Wasm target".to_owned());
            }
            if cpu.is_some() && target != Target::Native {
                return Err("--cpu requires the native target".to_owned());
            }
            let emit = emit.unwrap_or(match target {
                Target::Native => Emit::Executable,
                Target::Wasm32WasiP1 => Emit::Wasm,
            });
            if !matches!(
                (target, emit),
                (Target::Native, Emit::Object | Emit::Executable)
                    | (Target::Wasm32WasiP1, Emit::Wasm)
            ) {
                return Err("the selected emit kind does not match the target".to_owned());
            }
            if profile.is_some()
                && (target != Target::Native || optimization != OptimizationLevel::O3)
            {
                return Err("profiling requires native -O3".into());
            }
            if matches!(profile, Some(Profile::Generate)) && emit != Emit::Object {
                return Err("--profile-generate requires --emit=obj".into());
            }
            Ok(Action::Build {
                source,
                output,
                target,
                optimization,
                cpu: cpu.unwrap_or_default(),
                profile,
                emit,
                message_format,
                agent,
            })
        }
        _ => Err(format!("unknown command {command}")),
    }
}

fn parse_cpu(value: &str) -> Result<NativeCpu, String> {
    match value {
        "generic" => Ok(NativeCpu::Generic),
        "native" => Ok(NativeCpu::Native),
        "avx2" => Ok(NativeCpu::Avx2),
        _ => Err(format!(
            "unknown CPU {value}, expected generic, native or avx2"
        )),
    }
}

fn parse_target(value: &str) -> Result<Target, String> {
    match value {
        "native" => Ok(Target::Native),
        "wasm32-wasip1" => Ok(Target::Wasm32WasiP1),
        _ => Err(format!("unknown target {value}")),
    }
}

fn parse_emit(value: &str) -> Result<Emit, String> {
    match value {
        "obj" => Ok(Emit::Object),
        "exe" => Ok(Emit::Executable),
        "wasm" => Ok(Emit::Wasm),
        _ => Err(format!("unknown emit kind {value}")),
    }
}

fn run(action: Action) -> u8 {
    let message_format = match &action {
        Action::Check { message_format, .. } | Action::Build { message_format, .. } => {
            *message_format
        }
        _ => MessageFormat::Human,
    };
    let (source_path, target, optimization) = match &action {
        Action::Help => {
            println!("{USAGE}");
            return 0;
        }
        Action::Check { source, agent, .. } => (
            source,
            if *agent {
                Target::Wasm32WasiP1
            } else {
                Target::Native
            },
            OptimizationLevel::O0,
        ),
        Action::EmitMir { source, optimize } => (
            source,
            Target::Native,
            if *optimize {
                OptimizationLevel::O2
            } else {
                OptimizationLevel::O0
            },
        ),
        Action::Build {
            source,
            target,
            optimization,
            ..
        } => (source, *target, *optimization),
    };
    let mut sources = SourceMap::new();
    const AGENT_INPUT_LIMIT: usize = 256 * 1024;
    let agent = matches!(
        &action,
        Action::Check { agent: true, .. } | Action::Build { agent: true, .. }
    );
    let input = if agent {
        fs::File::open(source_path).and_then(|file| {
            let mut bytes = Vec::new();
            file.take(AGENT_INPUT_LIMIT as u64 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > AGENT_INPUT_LIMIT {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "agent source exceeds 256 KiB",
                ));
            }
            String::from_utf8(bytes)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        })
    } else {
        fs::read_to_string(source_path)
    };
    let source = match input {
        Ok(source) => source,
        Err(error) => {
            let file = sources.add_file(source_path.display().to_string(), "");
            let diagnostic = Diagnostic::error(
                "E4202",
                format!("cannot read {}: {error}", source_path.display()),
                Span::empty(file, 0),
            );
            render_errors(&[diagnostic], &sources, message_format);
            return 1;
        }
    };
    let file = sources.add_file(source_path.display().to_string(), source);
    let mut interner = Interner::new();
    let pointer_width = match target {
        Target::Wasm32WasiP1 => PointerWidth::Bits32,
        Target::Native if usize::BITS == 32 => PointerWidth::Bits32,
        Target::Native => PointerWidth::Bits64,
    };
    let mut mir = match frontend(&sources, file, &mut interner, pointer_width) {
        Ok(mir) => mir,
        Err(errors) => {
            render_errors(&errors, &sources, message_format);
            return 1;
        }
    };
    if optimization != OptimizationLevel::O0 && matches!(&action, Action::EmitMir { .. }) {
        steel_mir::optimize(&mut mir);
        if let Err(errors) = steel_mir::verify(&mir) {
            render_errors(&errors, &sources, message_format);
            return 1;
        }
    }
    match action {
        Action::Check { agent: true, .. } => {
            let options = CodegenOptions {
                target,
                ..CodegenOptions::default()
            };
            match steel_codegen::compile_agent(&mir, &interner, &options) {
                Ok(_) => 0,
                Err(errors) => {
                    render_errors(&errors, &sources, message_format);
                    1
                }
            }
        }
        Action::Check { .. } => 0,
        Action::EmitMir { .. } => {
            print!("{}", PrettyPrinter::print(&mir, &interner));
            0
        }
        Action::Build {
            output,
            target,
            optimization,
            cpu,
            profile,
            emit,
            agent,
            ..
        } => {
            if emit == Emit::Executable && !has_executable_main(&mir, &interner) {
                let error = Diagnostic::error(
                    "E4201",
                    "native executable requires fn main() -> i32 or void",
                    mir.functions
                        .first()
                        .map_or(Span::default(), |function| function.span),
                );
                render_errors(&[error], &sources, message_format);
                return 1;
            }
            let options = CodegenOptions {
                target,
                opt_level: optimization,
                output_path: output.clone(),
            };
            let compiled = if agent {
                steel_codegen::compile_agent(&mir, &interner, &options)
            } else {
                use steel_codegen::{PROFILE_LIMIT, Pgo};
                let mut text = String::new();
                let profile = match profile {
                    Some(Profile::Generate) => Pgo::Generate,
                    Some(Profile::Use(path)) => {
                        if let Err(error) = fs::File::open(&path).and_then(|f| {
                            f.take(PROFILE_LIMIT as u64 + 1).read_to_string(&mut text)
                        }) {
                            let diagnostic = Diagnostic::error(
                                "E4018",
                                format!("cannot read profile {}: {error}", path.display()),
                                Span::empty(file, 0),
                            );
                            render_errors(&[diagnostic], &sources, message_format);
                            return 1;
                        }
                        Pgo::Use(&text)
                    }
                    None => Pgo::Off,
                };
                steel_codegen::compile_profiled(&mir, &interner, &options, cpu, profile)
            };
            let bytes = match compiled {
                Ok(bytes) => bytes,
                Err(errors) => {
                    render_errors(&errors, &sources, message_format);
                    return 1;
                }
            };
            let result = match emit {
                Emit::Object | Emit::Wasm => fs::write(&output, bytes)
                    .map_err(|error| format!("cannot write {}: {error}", output.display())),
                Emit::Executable => link_executable(&bytes, &output),
            };
            match result {
                Ok(()) => 0,
                Err(message) => {
                    let diagnostic = Diagnostic::error("E4203", message, Span::empty(file, 0));
                    render_errors(&[diagnostic], &sources, message_format);
                    1
                }
            }
        }
        Action::Help => 0,
    }
}

fn frontend(
    sources: &SourceMap,
    file: FileId,
    interner: &mut Interner,
    pointer_width: PointerWidth,
) -> Result<MirProgram, Vec<Diagnostic>> {
    let source = sources.source(file).ok_or_else(|| {
        vec![Diagnostic::error(
            "E4200",
            "source file is unavailable",
            Span::empty(file, 0),
        )]
    })?;
    let ast = steel_parser::parse_source(source, file, interner)?;
    let hir = steel_hir::lower(&ast, interner)?;
    let typed = steel_types::check_with_pointer_width(hir, interner, pointer_width)?;
    steel_mir::lower(&typed)
}

fn render_errors(errors: &[Diagnostic], sources: &SourceMap, format: MessageFormat) {
    for error in errors {
        match format {
            MessageFormat::Human => eprintln!("{}\n", error.render(sources)),
            MessageFormat::Json => eprintln!("{}", error.render_json(sources)),
        }
    }
}

fn has_executable_main(mir: &MirProgram, interner: &Interner) -> bool {
    mir.functions.iter().any(|function| {
        interner.resolve(function.name) == Some("main")
            && function.parameters.iter().all(|value| {
                matches!(
                    function.values.get(value.0 as usize),
                    Some(steel_types::Type::Capability(_))
                )
            })
            && matches!(
                function.return_type,
                steel_types::Type::I32 | steel_types::Type::Void
            )
    })
}

fn link_executable(object: &[u8], output: &Path) -> Result<(), String> {
    let (object_path, mut file) = create_temporary_object(output)?;
    let write_result = file.write_all(object);
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&object_path);
        return Err(format!(
            "cannot write temporary object {}: {error}",
            object_path.display()
        ));
    }
    let result = invoke_linker(&object_path, output);
    let _ = fs::remove_file(&object_path);
    result
}

fn create_temporary_object(output: &Path) -> Result<(PathBuf, fs::File), String> {
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let extension = if cfg!(windows) { "obj" } else { "o" };
    for attempt in 0..100_u32 {
        let path = parent.join(format!(
            ".steel-{}-{attempt}.{extension}",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "cannot create temporary object in {}: {error}",
                    parent.display()
                ));
            }
        }
    }
    Err("cannot create a unique temporary object".to_owned())
}

fn invoke_linker(object: &Path, output: &Path) -> Result<(), String> {
    let mut candidates: Vec<(PathBuf, bool)> = ["cc", "clang", "gcc"]
        .into_iter()
        .map(|name| (PathBuf::from(name), false))
        .collect();
    if cfg!(windows) {
        candidates.push((PathBuf::from("cl"), false));
        if let Some(linker) = discover_msvc_linker() {
            candidates.push((linker, true));
        }
        candidates.push((PathBuf::from("link"), true));
    }
    let mut failures = Vec::new();
    for (linker, direct_msvc) in candidates {
        let mut command = Command::new(&linker);
        if direct_msvc {
            command
                .arg("/NOLOGO")
                .arg("/SUBSYSTEM:CONSOLE")
                .arg("/ENTRY:main")
                .arg("/NODEFAULTLIB")
                .arg(format!("/OUT:{}", output.display()))
                .arg(object);
        } else if linker == Path::new("cl") {
            command
                .arg("/nologo")
                .arg(object)
                .arg(format!("/Fe{}", output.display()));
        } else {
            command.arg(object).arg("-o").arg(output);
        }
        match command.output() {
            Ok(result) if result.status.success() => return Ok(()),
            Ok(result) => {
                failures.push(format!(
                    "{} failed with {}. {}",
                    linker.display(),
                    result.status,
                    String::from_utf8_lossy(&result.stderr).trim()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => failures.push(format!("cannot run {}: {error}", linker.display())),
        }
    }
    if failures.is_empty() {
        Err("no system linker was found. Install a C toolchain or use --emit=obj".to_owned())
    } else {
        Err(failures.join("\n"))
    }
}

fn discover_msvc_linker() -> Option<PathBuf> {
    let program_files = std::env::var_os("ProgramFiles(x86)")?;
    let vswhere =
        PathBuf::from(program_files).join("Microsoft Visual Studio/Installer/vswhere.exe");
    let result = Command::new(vswhere)
        .args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()
        .ok()?;
    if !result.status.success() {
        return None;
    }
    let installation = String::from_utf8(result.stdout).ok()?;
    let installation = installation.lines().find(|line| !line.trim().is_empty())?;
    let toolsets = Path::new(installation.trim()).join("VC/Tools/MSVC");
    let mut versions: Vec<_> = fs::read_dir(toolsets)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    versions.sort();
    let target_arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "x86" => "x86",
        "aarch64" => "arm64",
        _ => return None,
    };
    for version in versions.into_iter().rev() {
        for host in ["Hostx64", "Hostx86", "Hostarm64"] {
            let linker = version
                .join("bin")
                .join(host)
                .join(target_arch)
                .join("link.exe");
            if linker.is_file() {
                return Some(linker);
            }
        }
    }
    None
}
