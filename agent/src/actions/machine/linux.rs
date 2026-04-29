pub fn restart_host(_parameters : &TestParameters) -> MoxidizeResult<()> {
    sync();
    reboot(RB_AUTOBOOT);
}