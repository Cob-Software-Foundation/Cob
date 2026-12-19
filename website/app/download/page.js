import { BASE, VERSION } from "../../lib";

export const metadata = { title: "Download" };

const OS = [
  ["Windows", [["64-bit", "windows-amd64"], ["32-bit", "windows-386"], ["ARM64", "windows-arm64"]]],
  ["macOS", [["Apple Silicon", "darwin-arm64"], ["Intel", "darwin-amd64"]]],
  ["Linux", [["amd64", "linux-amd64"], ["arm64", "linux-arm64"], ["386", "linux-386"], ["arm32", "linux-arm32"]]],
];

export default function Download() {
  return (
    <div className="wrap page">
      <h1>Download Cob {VERSION}</h1>
      <p className="lede">Every download has cob_interp, popcorn_comp and farmer, plus Zig for the compiler. Windows ARM32 is not built.</p>
      <div className="plats">
        {OS.map(([os, files]) => (
          <section key={os}>
            <h2>{os}</h2>
            {files.map(([label, f]) => (
              <a key={f} className="btn ghost" href={`${BASE}/cob-${f}.zip`}>{label} <small>.zip</small></a>
            ))}
          </section>
        ))}
      </div>
      <p className="sub"><a href={`${BASE}/checksums.txt`}>SHA-256 checksums</a> · debug symbols are published beside each zip as cob-&lt;platform&gt;-symbols.zip.</p>

      <h2>Debian or Ubuntu</h2>
      <p className="sub">One signed package, csf-cob, carries all four Linux builds and keeps the one for your machine.</p>
      <pre className="code">{`sudo mkdir -p /etc/apt/keyrings
curl -fsSL https://downloads.pixel-pulse.dev/apt/cob-gpg-public-key.asc | sudo tee /etc/apt/keyrings/csf-cob.asc > /dev/null
echo "deb [signed-by=/etc/apt/keyrings/csf-cob.asc] https://downloads.pixel-pulse.dev/apt stable main" | sudo tee /etc/apt/sources.list.d/csf-cob.list
sudo apt update && sudo apt install csf-cob`}</pre>

      <h2>Docker</h2>
      <pre className="code">{`docker run -it --rm ghcr.io/cob-software-foundation/cob
docker run --rm -v "$PWD:/work" ghcr.io/cob-software-foundation/cob hello.cob`}</pre>
    </div>
  );
}
