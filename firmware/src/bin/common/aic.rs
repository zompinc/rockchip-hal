//! Powering and booting the AIC8800D80 module, shared by the Bluetooth
//! programs: Bluetooth patches and Wi-Fi firmware through its boot ROM, as
//! dram-aic-boot.

use core::fmt::Write;
use rockchip_hal::{
    aic8800::{
        self, Aic8800,
        boot::{self, Firmware},
    },
    gpio::Pin,
    grf,
    sdio::Card,
    sdmmc::Host,
    timer,
    uart::Uart2,
};

/// `WL_REG_ON`, the module's power enable: `GPIO0_C0`, high for on.
const WL_REG_ON: Pin = Pin::new(0, 16);
/// `BT_REG_ON`, its Bluetooth enable: `GPIO0_C1`, high for on.
const BT_REG_ON: Pin = Pin::new(0, 17);

/// The HCI rate the Bluetooth patch table configures (`BTMODE_VALUES`).
pub const HCI_BAUD: u32 = 1_500_000;

macro_rules! fw {
    ($name:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../aic-fw/", $name))
    };
}

const FIRMWARE: Firmware<'static> = Firmware {
    table: fw!("fw_patch_table_8800d80_u02.bin"),
    adid: fw!("fw_adid_8800d80_u02.bin"),
    patch: fw!("fw_patch_8800d80_u02.bin"),
    ext: &[fw!("fw_patch_8800d80_u02_ext0.bin")],
    wifi: fw!("fmacfw_8800d80_u02.bin"),
};

/// Powers the module off and on with Bluetooth enabled, then boots it.
/// Afterwards its Bluetooth controller answers HCI on UART1 at [`HCI_BAUD`].
pub fn bring_up(uart: &mut Uart2) -> Result<(), boot::BootError> {
    grf::wifi_reg_on();
    grf::bt_reg_on();
    grf::on_board_antenna();
    WL_REG_ON.set_output(false);
    BT_REG_ON.set_output(false);
    timer::delay_us(50_000);
    WL_REG_ON.set_output(true);
    BT_REG_ON.set_output(true);
    timer::delay_us(100_000);

    let chip = |name| move |e| boot::BootError::Chip(name, e);
    let mut host = Host::sdmmc1();
    host.init()
        .map_err(|e| boot::BootError::Chip("host init", aic8800::Error::Sdio(e.into())))?;
    let card = Card::init(&mut host).map_err(|e| chip("card init")(e.into()))?;
    #[expect(
        clippy::large_stack_arrays,
        reason = "programs in DRAM have a 1 MiB stack (link-dram.x)"
    )]
    let mut rx = [0; 0x70 * 512];
    let mut aic = Aic8800::new(card, &mut rx).map_err(chip("function 1 setup"))?;
    let start = timer::now_us();
    let status = boot::boot(&mut aic, &FIRMWARE, |_, _| {})?;
    writeln!(
        uart,
        "module booted in {} ms; status {status:#010x}",
        (timer::now_us() - start) / 1000
    )
    .ok();
    Ok(())
}
