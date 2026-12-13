#define _GNU_SOURCE
#include <pthread.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
// Dedicated joinable pthread, caller-owned page-aligned stack. Sample only
// after join. Includes ABI/TLS startup and is not equivalent to process RSS.
size_t highwater(void *(*entry)(void *), void *p){
    const size_t n=16*1024*1024;
    unsigned char *s=aligned_alloc(4096,n);
    if(!s)abort();
    memset(s,0xa5,n);
    pthread_attr_t a;
    pthread_t t;
    if(pthread_attr_init(&a) || pthread_attr_setstack(&a,s,n) ||
       pthread_create(&t,&a,entry,p) || pthread_join(t,NULL)) abort();
    size_t i=0;
    while(i<n && s[i]==0xa5) ++i;
    if(i<4096)abort();
    pthread_attr_destroy(&a);
    free(s);
    return n-i;
}
