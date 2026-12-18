# Skyward-vivo for iQOO Z5 (PD2148)

本分支基于 **Type010/skyward-vivo** 的 `v2.1` 标签（上游 [kirklin/skyward](https://github.com/kirklin/skyward)）
针对 **iQOO Z5（PD2148 / V2148A，SM7325 / yupik，Android 13，内核 5.4.281-qgki）**
的个人移植，协议 GPL-3.0-or-later。保留 Kirk Lin 的版权声明、原仓库 `LICENSE`
以及 Type010（2026-11-23）的修改署名；本分支的 PD2148 移植修改由仓库所有者完成
（2026-12-19）。非官方项目，与原作者、vivo 无隶属关系。

## 设备说明

- 无独立 `recovery` / `init_boot` 分区：内核、ramdisk、`/system/bin/recovery`
  （由 Skyward 替换）全在 `boot_a/b` 里；`boot` 分区 96 MiB。
- 系统为 FBE（`aes-256-xts:aes-512-cts:v2+inlinecrypt_optimized+wrappedkey_v0`），
  Keymaster 为 HIDL `android.hardware.keymaster@4.1::IKeymasterDevice/default`，
  gatekeeper 1.0，boot control 1.1，无 AIDL KeyMint，无 weaver。
- Z5 未设置锁屏密码时没有 `/data/system_de/0/spblob`，CE key
  （`/data/misc/vold/user_keys/ce/0/current`）的 `stretching` 为 `nopassword`，
  由 Keymaster 硬件直接包裹。
- 面板驱动（5.4.281 `msm_drm`）在 `dsi_panel_set_lp2` 会 kernel panic，
  且 CRTC 关闭再打开后 DSI 不恢复出图。

## 相对上游的主要改动

1. **HIDL Keymaster 4.1 后端**
   - 新增 `crates/skyward-crypto/src/keymaster.rs`（getHardwareInfo /
     getKeyCharacteristics / exportKey(RAW) / upgradeKey / begin-update-finish / abort）。
   - `crates/skyward-crypto/src/keymint.rs` 从 AIDL KeyMint 改为 `Aidl | Hidl` 双后端枚举，
     `KeyMint::open(binder, hardware)` 先试 AIDL 再试 HIDL 4.1/4.0。
   - `crates/skyward-binder/src/hidl.rs` 扩展 `Message::keep/buffer(parent handle+offset)`、
     `Answer::u64/text`。
2. **模块/资源路径**（`crates/skyward/src/secure.rs`）
   - `BUNDLE_DIRS` 增加 `/mnt/system/system/system_ext/apex`：Z5 无独立
     `system_ext` 分区，VNDK v30 位于 `system/system_ext/apex`。
3. **账号表**（`crates/skyward-sys/src/ueventd.rs`）
   - 读取 `/mnt/system/system/etc/{passwd,group}` 并补齐 `inet(3003)` 等标准 AID
     （vendor 的 `ssgtzd` 等服务的 socket 组为 `system:inet`）。
4. **无锁屏用户的 CE key**（`crates/skyward-crypto/src/data.rs`）
   - 新增 `open_user_without_blob()`：当用户没有 `spblob` 目录时，
     直接以 `Unwrap::Hardware` 解包 `user_keys/ce/<user>/current` 并 `add_key`。
4b. **有锁屏密码（PIN/密码）的用户解密**
   - `crates/skyward/src/keys.rs`：启动密钥服务前设置
     `vendor.gatekeeper.disable_spu=true`。Z5 的 `vendor/build.prop` 里有这条属性，
     但 recovery 不会加载 vendor build.prop；缺省时 vivo gatekeeper HAL 会走 SPU
     路径，在 `KeymasterUtils::spu_init` 里申请 SPU ION heap（0x4000）失败直接 abort，
     表现为 `the other side is gone`。
   - `crates/skyward-crypto/src/keystore.rs`：`stretching` 文件接受 `none`
     （设置锁屏密码后 vold 写入的值；无锁屏时为 `nopassword`）。
5. **USB / MTP**（`crates/skyward-pack/src/mtp.rc`、`crates/skyward-sys/src/usb.rs`）
   - 去掉不存在的 `sys.usb.config_disable=0` 条件（否则从 `none` 切到
     `mtp,adb` 时 adbd 不再启动，`sys.usb.state` 卡在 `none`，拔插 USB 后 adb 断开）。
   - `usb::switch` 回退 adb 时记录结果到 kmsg。
6. **Z5 显示规避**（`crates/skyward-config/src/lib.rs`、`crates/skyward/src/ui.rs`）
   - `Display` 新增 `low_power`（默认 true）；`devices/PD2148.toml` 设为 `false`：
     熄屏时只关背光并把内容刷黑，不进入 LP2、不关 CRTC；
     亮屏直接重画。代价是熄屏时不会进 suspend。
7. **WLAN**（`devices/PD2148.toml`、`crates/skyward-config/src/lib.rs`、`crates/skyward/src/main.rs`）
   - `Wlan.service` 改为 `Option<String>`（独立运行的 supplicant 不注册服务）。
   - Z5 配置：`qca_cld3_qca6750`（`/vendor/lib/modules/qca_cld3_qca6750.ko`，
     icnss2/cnss2 内建于内核）、写 `/sys/kernel/icnss/wpss_boot=1`、
     从 `/vendor/firmware_mnt/image/qca6750/` 复制固件到 `/etc/firmware`、
     supplicant 为 `/vendor/bin/hw/wpa_supplicant`、接口 `wlan0`。
8. **密码掩码字形**（`crates/skyward-ui/src/pages.rs`）
   - 掩码从 `•`(U+2022) 改为 `●`(U+25CF)：Z5 镜像实际使用的
     `HYQiHei-EZS.ttf` 缺少 U+2022，输入密码时输入框会是空白。
9. **设备配置** `devices/PD2148.toml`（USB 属性替换、模块、固件分区、
   WLAN、备份 EFS、备份/清数据相关设置等）。

## 构建

依赖：Rust stable（本项目 `Cargo.toml` 为 edition 2024；`rust-toolchain.toml`
写的是 1.100.0，如本地未安装可用 `RUSTUP_TOOLCHAIN=stable` 覆盖），
Android NDK（r26d 验证过，`ANDROID_NDK_HOME` 指向 NDK 目录，含
`aarch64-linux-android30-clang`），`aarch64-linux-android` target。

```sh
export RUSTUP_TOOLCHAIN=stable
NDK=$HOME/android-ndk-r26d
BIN=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin
export CC_aarch64_linux_android=$BIN/aarch64-linux-android30-clang
export CXX_aarch64_linux_android=$BIN/aarch64-linux-android30-clang++
export AR_aarch64_linux_android=$BIN/llvm-ar
export RANLIB_aarch64_linux_android=$BIN/llvm-ranlib
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$BIN/aarch64-linux-android30-clang
export CARGO_TARGET_AARCH64_LINUX_ANDROID_AR=$BIN/llvm-ar

cargo build --release --target aarch64-linux-android -p skyward -p skyward-system-init
cargo build --release -p skyward-pack
```

> 原开发时使用本地 `cargo vendor` 离线构建（`work/cargo-vendor`），
> 本仓库未附带 vendor 目录，联网环境 `cargo` 会按 `Cargo.lock` 从
> crates.io 拉取依赖；离线请自行 `cargo vendor` 并配置 `.cargo/config.toml`。
> 若你像作者一样需要在隔离环境构建，可用上面的环境变量再加 `--offline`。

## 打包 recovery 镜像

1. 从手机提取**原厂完整 `boot_b` 分区镜像**（含末尾 AVB footer，96 MiB）：

   ```sh
   adb shell 'su -c "dd if=/dev/block/by-name/boot_b of=/sdcard/boot_b.img"'
   adb pull /sdcard/boot_b.img
   ```

2. 字体：Z5 实际可用的是 vivo 系统字体 `HYQiHei-EZS.ttf`（**版权属于 vivo，
   本仓库不附带**，请自行从手机提取放到 `resources/fonts/HYQiHei-EZS.ttf`；
   上游自带的 `MiSansVF.ttf` 是可变字体，当前字体解析器会报 `InvalidFont`，
   不要用它给 Z5 打包）。

3. 打包：

   ```sh
   target/release/skyward-pack recovery \
     --stock boot_b.img \
     --binary target/aarch64-linux-android/release/skyward \
     --system-init target/aarch64-linux-android/release/system-init \
     --config devices/PD2148.toml \
     --font resources/fonts/HYQiHei-EZS.ttf \
     --mono resources/fonts/KirkMono-Regular.ttf \
     --mono-license resources/fonts/KirkMono-OFL.txt \
     --partition boot \
     --out Skyward_PD2148.img
   ```

## 刷写

当前系统在 slot `_b` 时：

```sh
fastboot flash boot_b Skyward_PD2148.img
```

或在已 root 的系统里 `adb push` 后 `su -c "dd if=... of=/dev/block/by-name/boot_b"`。
**不要改 `vbmeta_a/b`**（vivo ABL 强校验，改动会卡 fastboot）；`vbmeta_system` 可动。
刷写 boot 有风险，请先备份原厂 boot_a/boot_b，后果自负。

## 已知限制

- Z5 没有 `recovery` / `init_boot` 分区，Skyward 的多系统（双系统）功能在此布局下不启用。
- 为避开 Z5 内核显示驱动的两个 bug（`dsi_panel_set_lp2` panic、CRTC 关开后不出图），
  `low_power=false` 下熄屏只关背光/保持黑帧，不会进入 suspend。
- 镜像中的字体（HYQiHei）版权归 vivo；如需再分发请注意这一点。
