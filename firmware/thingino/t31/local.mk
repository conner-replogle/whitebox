# whitebox: make overrides for Ingenic T31 cameras (thingino reads this
# before its own packages, through BR2_PACKAGE_OVERRIDE_FILE).

# Some T31 microSD slots fail at thingino's 48 MHz MMC0 clock (setup errors
# right after the switch to high speed; CMD18 reads hang the controller).
# Cap MMC0 at 24 MHz. thingino-kopt hardcodes 48 MHz in this macro and defines
# it after us: `override` keeps ours. `cargo xtask firmware` checks the built
# kernel config says 24 MHz.
override define THINGINO_KOPT_LINUX_CONFIG_FIXUPS_MMC0
	$(call KCONFIG_ENABLE_OPT,CONFIG_$(KOPT_MMC_SYM)_MMC0)
	$(call KCONFIG_SET_OPT,CONFIG_MMC0_MAX_FREQ,24000000)
endef
