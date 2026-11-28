use ce_core::{Error, Result, invalid};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::windows::process::CommandExt;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

pub const SDK: &str = include_str!("../../../sdk/cer.hpp");
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum BuildProfile {
    Debug,
    Release,
}
impl std::str::FromStr for BuildProfile {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self> {
        match value {
            "debug" => Ok(Self::Debug),
            "release" => Ok(Self::Release),
            _ => Err(invalid("profile must be debug or release")),
        }
    }
}
#[derive(Debug, Serialize, Deserialize)]
pub struct CompiledScript {
    pub dll: PathBuf,
    pub compiler: String,
    pub elapsed_seconds: f64,
    pub cache_hit: bool,
}
#[derive(Serialize, Deserialize)]
struct CacheEntry {
    dll: PathBuf,
    dependencies: Vec<(PathBuf, String)>,
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn compiler_path(path: &Path) -> Result<PathBuf> {
    let text = path
        .to_str()
        .ok_or_else(|| invalid("MSVC paths must be valid Unicode"))?;
    if let Some(unc) = text.strip_prefix("\\\\?\\UNC\\") {
        Ok(PathBuf::from(format!("\\\\{unc}")))
    } else {
        Ok(PathBuf::from(text.strip_prefix("\\\\?\\").unwrap_or(text)))
    }
}
fn tool_environment() -> Result<BTreeMap<String, String>> {
    let installer = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Program Files (x86)"));
    let vswhere = installer.join("Microsoft Visual Studio/Installer/vswhere.exe");
    let output = Command::new(vswhere)
        .args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()?;
    if !output.status.success() {
        return Err(invalid("vswhere could not locate MSVC"));
    }
    let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if root.is_empty() {
        return Err(invalid("MSVC x64 build tools are required"));
    }
    let vcvars = PathBuf::from(root).join("VC/Auxiliary/Build/vcvars64.bat");
    // Only a discovered installation path enters cmd. User source paths go directly to cl.exe.
    if vcvars.to_string_lossy().contains(['"', '\r', '\n', '%']) {
        return Err(invalid("unsupported MSVC installation path"));
    }
    let command = format!("\"\"{}\" >nul && set\"", vcvars.display());
    let output = Command::new("cmd.exe")
        .args(["/d", "/s", "/c"])
        .raw_arg(&command)
        .output()?;
    if !output.status.success() {
        return Err(invalid("MSVC environment initialization failed"));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| !key.is_empty())
        .map(|(key, value)| (key.into(), value.into()))
        .collect())
}
pub fn compile(source: &Path, profile: BuildProfile, cache: &Path) -> Result<CompiledScript> {
    let started = Instant::now();
    let source = compiler_path(&source.canonicalize()?)?;
    let environment = tool_environment()?;
    let tools = environment
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("VCToolsInstallDir"))
        .map(|(_, v)| PathBuf::from(v))
        .ok_or_else(|| invalid("VCToolsInstallDir missing"))?;
    let compiler = tools.join("bin/Hostx64/x64/cl.exe");
    let version = Command::new(&compiler).envs(&environment).output()?;
    let identity = format!(
        "{}\n{}\n{}",
        compiler.display(),
        String::from_utf8_lossy(&version.stdout),
        String::from_utf8_lossy(&version.stderr)
    );
    let mut hasher = Sha256::new();
    hasher.update(fs::read(&source)?);
    hasher.update(source.to_string_lossy().as_bytes());
    hasher.update(SDK);
    hasher.update(&identity);
    hasher.update(format!("{profile:?}"));
    for (key, value) in &environment {
        if ["include", "lib", "windowssdkversion"].contains(&key.to_ascii_lowercase().as_str()) {
            hasher.update(key);
            hasher.update(value);
        }
    }
    let key = format!("{:x}", hasher.finalize());
    fs::create_dir_all(cache)?;
    let cache = compiler_path(&cache.canonicalize()?)?;
    let manifest = cache.join(format!("{}.json", &key[..24]));
    if let Ok(entry) = fs::read(&manifest).and_then(|bytes| {
        serde_json::from_slice::<CacheEntry>(&bytes).map_err(std::io::Error::other)
    }) && entry.dll.is_file()
        && entry
            .dependencies
            .iter()
            .all(|(path, digest)| fs::read(path).is_ok_and(|bytes| hash(&bytes) == *digest))
    {
        return Ok(CompiledScript {
            dll: entry.dll,
            compiler: identity,
            elapsed_seconds: started.elapsed().as_secs_f64(),
            cache_hit: true,
        });
    }
    let stage = tempfile::Builder::new()
        .prefix("build-")
        .tempdir_in(&cache)?;
    fs::write(stage.path().join("cer.hpp"), SDK)?;
    let mut command = Command::new(compiler);
    command.envs(environment).current_dir(stage.path());
    command.args(["/nologo", "/LD", "/std:c++17", "/EHsc", "/W4", "/MD", "/FC"]);
    command
        .arg(format!("/I{}", stage.path().display()))
        .arg(&source)
        .args([
            "/Foscript.obj",
            "/Fescript.dll",
            "/sourceDependencies",
            "dependencies.json",
        ]);
    match profile {
        BuildProfile::Debug => {
            command.args(["/Od", "/Zi", "/Fdscript-compile.pdb"]);
        }
        BuildProfile::Release => {
            command.arg("/O2");
        }
    }
    command.args(["/link", "/INCREMENTAL:NO"]);
    if profile == BuildProfile::Debug {
        command.args(["/DEBUG:FULL", "/PDB:script.pdb"]);
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(Error::Script(format!(
            "C++ compilation failed\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let dependencies: serde_json::Value =
        serde_json::from_slice(&fs::read(stage.path().join("dependencies.json"))?)
            .map_err(|e| invalid(e.to_string()))?;
    let mut files = vec![source];
    if let Some(includes) = dependencies
        .pointer("/Data/Includes")
        .and_then(serde_json::Value::as_array)
    {
        files.extend(
            includes
                .iter()
                .filter_map(|v| v.as_str())
                .map(PathBuf::from),
        );
    }
    let dependencies = files
        .into_iter()
        .filter(|p| !p.starts_with(stage.path()))
        .map(|path| Ok((path.clone(), hash(&fs::read(path)?))))
        .collect::<Result<Vec<_>>>()?;
    let directory = stage.keep();
    let dll = directory.join("script.dll");
    let entry = CacheEntry {
        dll: dll.clone(),
        dependencies,
    };
    let mut temporary = tempfile::NamedTempFile::new_in(&cache)?;
    temporary.write_all(&serde_json::to_vec_pretty(&entry).map_err(|e| invalid(e.to_string()))?)?;
    temporary.persist(&manifest).map_err(|e| e.error)?;
    Ok(CompiledScript {
        dll,
        compiler: identity,
        elapsed_seconds: started.elapsed().as_secs_f64(),
        cache_hit: false,
    })
}
