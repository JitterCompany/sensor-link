/* Standalone image for the STM32L4R7. The last 8 KB of flash hold the device's
   config and certificates, so flashing this image leaves them alone. */
MEMORY
{
  FLASH : ORIGIN = 0x08000000, LENGTH = 2M - 8K
  RAM : ORIGIN = 0x20000000, LENGTH = 640K - 256
  /* RTT control block at a fixed address, so a capture tool needs no ELF */
  RAM_RTT : ORIGIN = ORIGIN(RAM) + LENGTH(RAM), LENGTH = 256
}

SECTIONS
{
  .rtt_cb (NOLOAD) : ALIGN(4)
  {
    KEEP(*(.rtt_cb))
  } > RAM_RTT
}
