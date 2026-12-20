"""Build the isolated pilot from the checked-out production methods."""
from pathlib import Path
import sys

out = Path(sys.argv[1])
(out / "src").mkdir(parents=True, exist_ok=True)
content = Path("peer-fabric/src/content.rs").read_text()
operator = Path("daemon-core/src/operator.rs").read_text()


def section(text, start, end):
    if text.count(start) != 1:
        raise ValueError(f"review changed production boundary {start}")
    pos = text.index(start)
    return text[pos:text.index(end, pos) + len(end)]


parts = [section(content, "pub const " + name + ":", ";")
         for name in ("CONTENT_KEY_CONTEXT", "CONTENT_KEY_LEN", "NAR_HASH_LEN")]
parts += [section(content, "pub struct ContentKey(", ");"),
          "impl ContentKey {",
          section(content, "    pub fn derive_from_signed_nar_hash(", "\n    }"),
          "}",
          section(operator, "#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]\n"
                  "pub struct PrivacyPolicy {", "\n}"),
          "impl PrivacyPolicy {",
          section(operator, "    pub fn store_path(&self, full:", "\n    }"), "}"]
here = Path(__file__).parent
(out / "src/lib.rs").write_text("\n".join(parts) + "\n" + (here / "cases.rs").read_text())
(out / "Cargo.toml").write_text("""[package]
name = "disclosure-probes"
version = "0.1.0"
edition = "2021"
[dependencies]
blake3 = "=1.8.6"
paralegal = { path = "../tool/crates/paralegal" }
[workspace]
""")
