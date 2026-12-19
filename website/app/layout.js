import Link from "next/link";
import "./globals.css";
import { GH, DOCS, VERSION } from "../lib";

export const metadata = {
  title: { default: "Cob — small scripts, real binaries", template: "%s — Cob" },
  description: "Cob is a small corn-themed language with an interpreter, a native compiler and a package manager.",
};

export default function RootLayout({ children }) {
  return (
    <html lang="en">
      <body>
        <header className="nav">
          <Link href="/" className="logo">Cob</Link>
          <nav>
            <Link href="/about">About</Link>
            <Link href="/community">Community</Link>
            <a href={DOCS}>Docs</a>
            <a href={GH}>GitHub</a>
            <Link href="/download" className="btn sm">Download</Link>
          </nav>
        </header>
        <main>{children}</main>
        <footer>
          <p>Cob {VERSION} · Project Obsidian Falcon · PolyForm Noncommercial</p>
          <p>
            <a href={`${GH}/blob/main/LICENSE.md`}>License</a>{" "}
            <a href={`${GH}/blob/main/.github/SECURITY.md`}>Security</a>{" "}
            <a href={`${GH}/issues`}>Issues</a>
          </p>
        </footer>
      </body>
    </html>
  );
}
