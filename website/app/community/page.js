import { GH, DOCS } from "../../lib";

export const metadata = { title: "Community" };

const ITEMS = [
  ["Report an issue", "Found a bug? A short .cob file and the exact command are the fastest way to get it fixed.", `${GH}/issues`, "Open an issue"],
  ["Contribute a fix", "The toolchain is Rust with a plain Makefile. Fork, branch, and open a pull request; CI builds nine targets on every PR.", GH, "View the repository"],
  ["Publish a library", "The package registry is static JSON served from its own repository. Add your metadata and farmer harvest can install it.", `${GH.replace("Cob", "cpi")}`, "Open the registry"],
  ["Report a security issue", "farmer handles untrusted zip archives and popcorn_comp generates shell commands. Please report problems privately first.", `${GH}/blob/main/.github/SECURITY.md`, "Security policy"],
  ["Read the docs", "The full language reference lives on its own site.", DOCS, "docs.cob.pixel-pulse.dev"],
];

export default function Community() {
  return (
    <div className="wrap page">
      <h1>Built in the open</h1>
      <p className="lede">Everything happens on GitHub, in the same couple of repositories.</p>
      <div className="rows">
        {ITEMS.map(([t, d, href, cta]) => (
          <a key={t} href={href}><h2>{t}</h2><p>{d}</p><span>{cta}</span></a>
        ))}
      </div>
    </div>
  );
}
