class Lumos < Formula
  desc "Native Bash 5+ line-editor plugin with ghost autosuggestions, syntax highlighting, and inline fuzzy pickers"
  homepage "https://github.com/christian-deleon/lumos"
  version "0.4.0"
  license "MIT"

  head "https://github.com/christian-deleon/lumos.git", branch: "main"

  on_macos do
    on_arm do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-darwin_aarch64.tar.gz"
      sha256 "3d61d31b7a37aac8dacff475877c6b86f0374d1ae03e956d1d233ab5367720c1"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-darwin_x86_64.tar.gz"
      sha256 "8f571072c0609a42c553c017b5ef92c00e25068d16d3c1daee8aab617504528a"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-linux_aarch64.tar.gz"
      sha256 "d27f6d4011c6f6e0fc803c12a8d2a2f0c94f78cc02049e6b0b376b92fd0b7d96"
    end
    on_intel do
      url "https://github.com/christian-deleon/lumos/releases/download/v#{version}/lumos-#{version}-linux_x86_64.tar.gz"
      sha256 "99f16c7814831649a0d726c5a11dc4b6252a185043884444ee80a85648af13e7"
    end
  end

  depends_on "bash"
  depends_on "rust" => :build if build.head?

  def install
    if build.head?
      system "cargo", "build", "--release", "--locked"
      so = OS.mac? ? "target/release/liblumos.dylib" : "target/release/liblumos.so"
      (lib/"lumos").install so => "lumos.so"
      (share/"lumos").install "share/lumos.bash"
    else
      (lib/"lumos").install "lumos.so"
      (share/"lumos").install "lumos.bash"
    end
  end

  def caveats
    <<~EOS
      Add this line to the end of your ~/.bashrc:
        [[ -f "#{HOMEBREW_PREFIX}/share/lumos/lumos.bash" ]] && source "#{HOMEBREW_PREFIX}/share/lumos/lumos.bash"

      On macOS, make sure you are running Homebrew's Bash 5+ (#{HOMEBREW_PREFIX}/bin/bash),
      not Apple's bundled Bash 3.2 (/bin/bash).
    EOS
  end

  test do
    assert_predicate lib/"lumos/lumos.so", :exist?
    assert_predicate share/"lumos/lumos.bash", :exist?
  end
end
