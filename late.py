import sys
f='kernel/src/mm/vm.rs'; s=open(f).read()
a=s.index("        unsafe {\n            core::ptr::copy_nonoverlapping(phys_to_virt(old), phys_to_virt(new)"); b=s.index("        };\n",a)+len("        };\n")
c=s[a:b]; s=s[:a]+s[b:]; k="        tlb::flush(pml4, Some(page));\n"; i=s.index(k)+len(k); s=s[:i]+c+s[i:]; open(f,'w').write(s)
