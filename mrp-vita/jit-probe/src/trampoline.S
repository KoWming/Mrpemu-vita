.syntax unified
.arm
.text
.align 2
.global probe_execute
.type probe_execute, %function
// r0=context (r0-r15 at 0..60, cpsr at64), r1=validated code image.
// Only guest r0-r9 ALU operations are allowed. No guest SP/LR/PC/memory.
probe_execute:
    push {r4-r12, lr}             // 40 bytes: preserve ABI, keep SP 8 aligned
    mrs r12, APSR
    push {r12, lr}                // 48 bytes total, save host flags too
    mov r10, r0                  // reserved context pointer
    mov r11, r1                  // reserved code entry, never in guest load
    ldr r12, [r10, #64]
    msr APSR_nzcvq, r12
    ldmia r10, {r0-r9}
    blx r11                      // native LR return, guest LR remains in ctx
    stmia r10, {r0-r9}            // store guest r2 BEFORE using scratch
    mrs r12, APSR
    and r12, r12, #0xf8000000
    ldr r0, [r10, #64]
    bic r0, r0, #0xf8000000
    orr r0, r0, r12               // preserve guest non-NZCVQ control bits
    str r0, [r10, #64]
    ldr r12, [sp]
    msr APSR_nzcvq, r12
    add sp, sp, #8
    pop {r4-r12, lr}
    bx lr
.size probe_execute, .-probe_execute

.align 2
.global probe_checked
.type probe_checked, %function
// r2 = report: observed SP, expected SP, r4..r11, observed flags.
// Independent outer guard verifies callee-preserved registers of trampoline.
probe_checked:
    push {r4-r12, lr}
    sub sp, sp, #16
    str r2, [sp, #8]
    mov r3, sp
    str r3, [sp, #12]
    mov r3, #0x5a
    str r3, [sp]
    mov r3, #0xa5
    str r3, [sp, #4]
    mov r4, #0x44
    mov r5, #0x55
    mov r6, #0x66
    mov r7, #0x77
    mov r8, #0x88
    mov r9, #0x99
    mov r10, #0xaa
    mov r11, #0xbb
    mov r3, #0xa8000000
    msr APSR_nzcvq, r3
    bl probe_execute
probe_checked_return:
    mrs r1, APSR
    ldr r2, [sp, #8]
    mov r3, sp
    str r3, [r2, #0]
    ldr r3, [sp, #12]
    str r3, [r2, #4]
    str r1, [r2, #40]
    ldr r3, [sp]
    str r3, [r2, #44]
    ldr r3, [sp, #4]
    str r3, [r2, #48]
    adr r3, probe_checked_return
    sub r3, lr, r3
    str r3, [r2, #52]           // LR restoration delta must be zero
    add r2, r2, #8
    stmia r2, {r4-r11}
    add sp, sp, #16
    pop {r4-r12, lr}
    bx lr
.size probe_checked, .-probe_checked
