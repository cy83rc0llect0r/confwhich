class Confwhich < Formula
  desc "Show which configuration files a command looks for, checks, and opens"
  homepage "https://github.com/cy83rc0llect0r/confwhich"
  version "0.1.0"
  license "MIT"

  # Linux-only tool: it drives strace and Linux syscalls.
  depends_on :linux
  depends_on "strace"

  # Static musl binaries per architecture, from the GitHub Release.
  # Replace both sha256 placeholders before committing the formula to
  # the tap (compute with: shasum -a 256 <tarball>).
  on_linux do
    if Hardware::CPU.intel?
      url "https://github.com/cy83rc0llect0r/confwhich/releases/download/v0.1.0/confwhich-v0.1.0-x86_64-unknown-linux-musl.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000" # x86_64
    end
    if Hardware::CPU.arm?
      url "https://github.com/cy83rc0llect0r/confwhich/releases/download/v0.1.0/confwhich-v0.1.0-aarch64-unknown-linux-musl.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000" # aarch64
    end
  end

  def install
    bin.install "confwhich"
  end

  def caveats
    <<~EOS
      confwhich runs commands under strace. brew installs strace
      automatically as a dependency (it is needed at run time, not build
      time).
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/confwhich --version")
    # Trace a command that touches /etc and check the report appears.
    assert_match "config files shown",
                 shell_output("#{bin}/confwhich --no-color -- cat /etc/hostname")
  end
end
